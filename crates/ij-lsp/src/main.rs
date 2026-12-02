//! `ij-lsp` — the process OpenIDEA starts as the "language server" for Java and
//! Kotlin, and the tool that puts everything in place for it.
//!
//! In its default mode it does not analyse anything itself: it bridges its own
//! stdin/stdout to the one shared `intellij-server` over TCP and registers the
//! library classes that server hands out as virtual documents, which is the step
//! the IDE's own connection never performs. One of these runs per IDE window;
//! the server behind them is shared, so the index is built once and survives
//! every window.
//!
//! The other modes — `setup`, `status`, `restore`, `serve`, `license`,
//! `settings` — do the deployment work. They live here rather than in the
//! plugin because a native program may write executable files, download 390 MB
//! archives and start detached processes, none of which a sandboxed plugin can
//! do.

mod app;
mod backend;
mod control;
mod deploy;
mod frame;
mod http;
mod inject;
mod langdef;
mod openidea;
mod paths;
mod proxy;
mod settings;

use std::path::PathBuf;
use std::process::ExitCode;

use backend::Backend;
use deploy::Layout;
use settings::Settings;

const USAGE: &str = "\
ij-lsp — intellij-server 的 stdio↔TCP 中转，以及它的部署工具

用法：
  ij-lsp [--backend host:port] [选项]   作为语言服务器运行（IDE 用这个）
  ij-lsp proxy [选项]                   同上
  ij-lsp setup [--json]                 装服务端、写语言定义、起服务端
  ij-lsp status [--json]                打印状态
  ij-lsp restore                        撤销本程序写的语言定义，停服务端
  ij-lsp restart                        重启共享服务端
  ij-lsp clear-index                    清掉 intellij-server 的索引缓存
  ij-lsp serve                          在 127.0.0.1 上开控制面，给插件 UI 用
  ij-lsp settings [键=值 …]             打印或修改设置
  ij-lsp license [status|trial|login|logout|activate <码>]
  ij-lsp backend-args                   打印写入语言定义的启动参数（调试用）

全局选项：
  --app-dir <dir>            安装目录；缺省从可执行文件位置推导
  --settings <path>          设置文件；缺省 <app-dir>/settings.json

proxy 模式选项：
  --backend <host:port>      共享 intellij-server 的监听地址（必填）
  --binary <path>            服务端可执行文件；仅在后端没人监听时用来启动它
  --system-path <dir>        服务端的 --system-path；同时决定锁文件位置
  --eula <hash>              服务端的 --eula（sha256(EULA.txt) 前 16 位）
  --region <name>            缺省 apac
  --data-sharing <mode>      缺省 none
  --idle-timeout <duration>  例如 30m；不给则用服务端默认
  --jvm-option <option>      可重复；仅用于启动服务端时
  --debug                    把中转日志打到 stderr

stdout 只写 LSP 帧，日志一律走 stderr。
";

fn usage_error(message: &str) -> ExitCode {
    eprintln!("ij-lsp: {message}\n\n{USAGE}");
    ExitCode::from(2)
}

fn failure(message: &str) -> ExitCode {
    eprintln!("ij-lsp: {message}");
    ExitCode::FAILURE
}

/// Everything before the mode name that all modes accept.
struct Globals {
    app: Option<String>,
    settings: Option<String>,
    rest: Vec<String>,
}

fn split_globals(raw: Vec<String>) -> Globals {
    let mut globals = Globals { app: None, settings: None, rest: Vec::new() };
    let mut args = raw.into_iter();
    while let Some(argument) = args.next() {
        let (flag, inline) = match argument.split_once('=') {
            Some((flag, value)) => (flag.to_owned(), Some(value.to_owned())),
            None => (argument.clone(), None),
        };
        let mut value = || -> Result<String, String> {
            match &inline {
                Some(value) => Ok(value.clone()),
                None => args.next().ok_or_else(|| format!("{flag} 需要一个值")),
            }
        };
        match flag.as_str() {
            "--app-dir" => match value() {
                Ok(value) => globals.app = Some(value),
                Err(message) => {
                    eprintln!("ij-lsp: {message}");
                    std::process::exit(2);
                }
            },
            "--settings" => match value() {
                Ok(value) => globals.settings = Some(value),
                Err(message) => {
                    eprintln!("ij-lsp: {message}");
                    std::process::exit(2);
                }
            },
            _ => globals.rest.push(argument),
        }
    }
    globals
}

fn layout(globals: &Globals) -> Result<Layout, String> {
    let app = paths::app_dir(globals.app.as_deref())?;
    let mut layout = Layout::new(app);
    if let Some(path) = &globals.settings {
        layout.settings = PathBuf::from(path);
    }
    Ok(layout)
}

fn main() -> ExitCode {
    let globals = split_globals(std::env::args().skip(1).collect());
    // The first word is a mode only when it is not a flag: the language
    // definition the IDE reads passes `--backend=…` straight through, and
    // treating that as a mode name would make the server fail to start.
    let first = globals.rest.first().map(String::as_str).unwrap_or_default();
    let is_proxy = first.is_empty() || first.starts_with('-') || first == "proxy";

    if is_proxy {
        let raw = if first == "proxy" { globals.rest[1..].to_vec() } else { globals.rest };
        return match proxy_mode(raw) {
            Ok(code) => code,
            Err(code) => code,
        };
    }

    match first {
        "--help" | "-h" | "help" => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        "--version" | "-V" => {
            println!("ij-lsp {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "setup" => with_layout(&globals, |layout| setup(&layout, &globals.rest[1..])),
        "status" => with_layout(&globals, |layout| status(&layout, &globals.rest[1..])),
        "restore" => with_layout(&globals, |layout| restore(&layout)),
        "restart" => with_layout(&globals, |layout| restart(&layout)),
        "clear-index" => match deploy::clear_index() {
            Ok(count) => {
                println!("清掉 {count} 个索引工作区");
                ExitCode::SUCCESS
            }
            Err(message) => failure(&message),
        },
        "serve" => with_layout(&globals, |layout| match control::serve(layout) {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => failure(&message),
        }),
        "settings" => with_layout(&globals, |layout| settings_mode(&layout, &globals.rest[1..])),
        "license" => with_layout(&globals, |layout| license(&layout, &globals.rest[1..])),
        "backend-args" => with_layout(&globals, |layout| backend_args(&layout)),
        other => usage_error(&format!("不认识的动作 `{other}`")),
    }
}

fn with_layout(globals: &Globals, run: impl FnOnce(&Layout) -> ExitCode) -> ExitCode {
    match layout(globals) {
        Ok(layout) => run(&layout),
        Err(message) => failure(&message),
    }
}

fn proxy_mode(raw: Vec<String>) -> Result<ExitCode, ExitCode> {
    let backend = match parse_proxy(raw) {
        Ok(Some(backend)) => backend,
        Ok(None) => return Ok(ExitCode::SUCCESS),
        Err(code) => return Err(code),
    };
    let socket = match backend.connect_or_start() {
        Ok(socket) => socket,
        Err(message) => return Ok(failure(&message)),
    };
    match proxy::Proxy::new(socket, backend.debug).run() {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(error) => Ok(failure(&format!("中转中断：{error}"))),
    }
}

/// Accepts both `--key=value` and `--key value`.
fn take_value(
    args: &mut impl Iterator<Item = String>,
    inline: Option<&str>,
    flag: &str,
) -> Result<String, ExitCode> {
    match inline {
        Some(value) => Ok(value.to_owned()),
        None => args
            .next()
            .ok_or_else(|| usage_error(&format!("{flag} 需要一个值"))),
    }
}

fn parse_proxy(raw: Vec<String>) -> Result<Option<Backend>, ExitCode> {
    let mut args = raw.into_iter();
    let mut address: Option<String> = None;
    let mut binary = None;
    let mut system_path = None;
    let mut eula = None;
    let mut region = "apac".to_owned();
    let mut data_sharing = "none".to_owned();
    let mut idle_timeout = None;
    let mut jvm_options: Vec<String> = Vec::new();
    let mut debug = std::env::var("IJ_LSP_DEBUG").is_ok_and(|v| v == "1");

    while let Some(argument) = args.next() {
        let (flag, inline) = match argument.split_once('=') {
            Some((flag, value)) => (flag.to_owned(), Some(value.to_owned())),
            None => (argument.clone(), None),
        };
        let inline = inline.as_deref();
        match flag.as_str() {
            "--help" | "-h" => {
                print!("{USAGE}");
                return Ok(None);
            }
            "--version" | "-V" => {
                println!("ij-lsp {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--debug" => debug = true,
            "--backend" => address = Some(take_value(&mut args, inline, "--backend")?),
            "--binary" => binary = Some(take_value(&mut args, inline, "--binary")?),
            "--system-path" => system_path = Some(take_value(&mut args, inline, "--system-path")?),
            "--eula" => eula = Some(take_value(&mut args, inline, "--eula")?),
            "--region" => region = take_value(&mut args, inline, "--region")?,
            "--data-sharing" => data_sharing = take_value(&mut args, inline, "--data-sharing")?,
            "--idle-timeout" => idle_timeout = Some(take_value(&mut args, inline, "--idle-timeout")?),
            "--jvm-option" => jvm_options.push(take_value(&mut args, inline, "--jvm-option")?),
            other => return Err(usage_error(&format!("不认识的参数 `{other}`"))),
        }
    }

    let address = address.ok_or_else(|| usage_error("缺少 --backend"))?;
    if !address.contains(':') {
        return Err(usage_error(&format!(
            "--backend 要写成 host:port，当前是 `{address}`"
        )));
    }
    Ok(Some(Backend {
        address,
        binary,
        system_path,
        eula,
        region,
        data_sharing,
        idle_timeout,
        jvm_options,
        debug,
    }))
}

fn wants_json(rest: &[String]) -> bool {
    rest.iter().any(|value| value == "--json")
}

fn setup(layout: &Layout, rest: &[String]) -> ExitCode {
    let mut settings = Settings::load(&layout.settings);
    let json = wants_json(rest);
    let mut steps: Vec<String> = Vec::new();
    let outcome = app::setup(layout, &mut settings, |step| {
        if json {
            steps.push(step.to_owned());
        } else {
            eprintln!("  · {step}");
        }
    });
    match outcome {
        Ok(outcome) => {
            if json {
                let value = serde_json::json!({ "ok": true, "outcome": outcome, "steps": steps });
                println!("{value}");
            } else {
                println!("服务端 {}", outcome.server);
                println!("EULA   {}", outcome.eula);
                println!("语言   {}", outcome.languages.join("、"));
                match outcome.pid {
                    Some(pid) => println!("服务端已在运行，pid {pid}，监听 {}", settings.address()),
                    None => println!("服务端没有起来"),
                }
                if outcome.trial_started {
                    println!("许可   已开始试用");
                }
            }
            ExitCode::SUCCESS
        }
        Err(message) => failure(&message),
    }
}

fn status(layout: &Layout, rest: &[String]) -> ExitCode {
    let settings = Settings::load(&layout.settings);
    let status = app::status(layout, &settings);
    if wants_json(rest) {
        match serde_json::to_string_pretty(&status) {
            Ok(text) => {
                println!("{text}");
                return ExitCode::SUCCESS;
            }
            Err(error) => return failure(&error.to_string()),
        }
    }
    println!("插件     {}", status.proxy_version);
    println!("安装目录 {}", status.app);
    println!("中转     {}", status.proxy);
    println!("语言目录 {}", status.lang_dir);
    println!(
        "服务端   {}{}",
        if status.server.present { "" } else { "（未安装）" },
        status.server.path
    );
    if !status.server.eula.is_empty() {
        println!("EULA     {}", status.server.eula);
    }
    println!("地址     {}", status.server.address);
    println!("JVM 参数 {}", status.jvm_options.join(" "));
    match status.server.pid {
        Some(pid) => println!("共享服务端 运行中 pid {pid}"),
        None => println!("共享服务端 没在跑"),
    }
    for language in &status.languages {
        let state = match language.kind.as_str() {
            "generated" => "已接管",
            "foreign" => "是你自己的定义，没有覆盖",
            _ => "没有",
        };
        println!("语言 {}  {}", language.name, state);
    }
    println!("许可     {}", status.license.headline());
    println!("代理     {}", status.proxy_route);
    println!("磁盘可用 {} MB", status.disk_free_mb);
    for note in &status.notes {
        println!("注意     {note}");
    }
    ExitCode::SUCCESS
}

fn restore(layout: &Layout) -> ExitCode {
    let settings = Settings::load(&layout.settings);
    match app::restore(layout, &settings) {
        Ok(removed) if removed.is_empty() => {
            println!("没有需要撤销的东西");
            ExitCode::SUCCESS
        }
        Ok(removed) => {
            println!("已撤销 {}", removed.join("、"));
            ExitCode::SUCCESS
        }
        Err(message) => failure(&message),
    }
}

fn restart(layout: &Layout) -> ExitCode {
    let mut settings = Settings::load(&layout.settings);
    if let Err(message) = deploy::stop(layout, settings.port) {
        return failure(&message);
    }
    let mut steps: Vec<String> = Vec::new();
    match app::setup(layout, &mut settings, |step| {
        eprintln!("  · {step}");
        steps.push(step.to_owned());
    }) {
        Ok(outcome) => {
            match outcome.pid {
                Some(pid) => println!("服务端已重启，pid {pid}，监听 {}", settings.address()),
                None => println!("服务端没有起来"),
            }
            ExitCode::SUCCESS
        }
        Err(message) => failure(&message),
    }
}

fn settings_mode(layout: &Layout, rest: &[String]) -> ExitCode {
    if rest.is_empty() {
        let settings = Settings::load(&layout.settings);
        match serde_json::to_string_pretty(&settings) {
            Ok(text) => {
                println!("{text}");
                println!("// {}", layout.settings.display());
                return ExitCode::SUCCESS;
            }
            Err(error) => return failure(&error.to_string()),
        }
    }
    // `key=value` pairs are turned into a JSON patch so one code path handles
    // both the terminal and the control plane.
    let mut patch = serde_json::Map::new();
    for pair in rest {
        let Some((key, value)) = pair.split_once('=') else {
            return usage_error(&format!("要写成 键=值，当前是 `{pair}`"));
        };
        let parsed = match value {
            "true" => serde_json::Value::Bool(true),
            "false" => serde_json::Value::Bool(false),
            other => match other.parse::<i64>() {
                Ok(number) => serde_json::Value::Number(number.into()),
                Err(_) => {
                    if other.starts_with('[') {
                        match serde_json::from_str(other) {
                            Ok(value) => value,
                            Err(error) => return usage_error(&format!("{key} 不是合法 JSON：{error}")),
                        }
                    } else {
                        serde_json::Value::String(other.to_owned())
                    }
                }
            },
        };
        patch.insert(key.to_owned(), parsed);
    }
    let current = Settings::load(&layout.settings);
    match app::patch_settings(layout, &current, &serde_json::Value::Object(patch).to_string()) {
        Ok(next) => match serde_json::to_string_pretty(&next) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => failure(&error.to_string()),
        },
        Err(message) => failure(&message),
    }
}

fn license(layout: &Layout, rest: &[String]) -> ExitCode {
    let settings = Settings::load(&layout.settings);
    let server = layout.server_binary(&settings);
    if !server.is_file() {
        return failure(&format!("服务端还没装：{}", server.display()));
    }
    let mut args: Vec<&str> = vec!["license"];
    let action = rest.first().map(String::as_str).unwrap_or("status");
    args.push(action);
    for extra in rest.get(1..).unwrap_or_default() {
        args.push(extra);
    }
    if action == "login" && !rest.iter().any(|value| value == "--code") {
        // No browser in a headless session, and the code flow works over SSH.
        args.push("--code");
    }
    let proxy = settings.license_options();
    // Login talks to the user, not to us: it prints a URL and waits for the code
    // to be typed. Capturing that output would leave the question unanswerable.
    if action == "login" {
        return match deploy::license_interactive(&server, &args[1..], &proxy) {
            Ok(0) => ExitCode::SUCCESS,
            Ok(code) => ExitCode::from(code as u8),
            Err(message) => failure(&message),
        };
    }
    match deploy::license(&server, &args[1..], &proxy) {
        Ok((code, output)) => {
            print!("{output}");
            if code == 0 { ExitCode::SUCCESS } else { ExitCode::from(code as u8) }
        }
        Err(message) => failure(&message),
    }
}

/// Prints the arguments a language definition should carry, so the definition
/// and this binary can be checked against each other without an IDE.
fn backend_args(layout: &Layout) -> ExitCode {
    let settings = Settings::load(&layout.settings);
    let server = layout.server_binary(&settings);
    let eula = if server.is_file() {
        deploy::eula_hash(&server).unwrap_or_default()
    } else {
        String::new()
    };
    let proxy = layout.proxy();
    let binary = server.to_string_lossy().into_owned();
    let system_path = layout.system_path.to_string_lossy().into_owned();
    let address = settings.address();
    let options = settings.jvm_options();
    let entry = langdef::ServerEntry {
        proxy: &proxy,
        binary: &binary,
        system_path: &system_path,
        eula: &eula,
        address: &address,
        region: &settings.region,
        data_sharing: &settings.data_sharing,
        idle_timeout: &settings.idle_timeout,
        jvm_options: &options,
    };
    let args = entry.args();
    println!("{}", args.iter().map(|value| langdef::toml_string(value)).collect::<Vec<_>>().join(", "));
    ExitCode::SUCCESS
}
