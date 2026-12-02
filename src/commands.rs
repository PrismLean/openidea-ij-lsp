//! The commands the IDE shows.
//!
//! Each one is a thin wrapper: the plugin owns the binary and the control plane,
//! `ij-lsp` owns everything else. A command either starts the plane or opens a
//! log tab that runs the proxy in the foreground, where every line it prints is
//! visible — nothing hides a slow or failing step behind a summary.

use openidea_plugin::host::Command;
use openidea_plugin::{host, Error, Invocation, NotificationLevel};

use crate::control;
use crate::install;
use crate::paths::Paths;
use crate::progress::Progress;
use crate::run;
use crate::settings;

/// Every command id, in the order the manifest lists them. The manifest test
/// checks this list against `plugin.toml`, so the two cannot drift apart.
pub const ALL: [&str; 9] = [
    "ij-lsp.setup",
    "ij-lsp.status",
    "ij-lsp.panel",
    "ij-lsp.restart",
    "ij-lsp.restore",
    "ij-lsp.clear-index",
    "ij-lsp.license",
    "ij-lsp.license-login",
    "ij-lsp.settings",
];

pub fn run(id: &str, paths: &Paths, _ctx: &Invocation) -> Result<Option<String>, Error> {
    match id {
        "ij-lsp.setup" => setup(paths).map(Some),
        "ij-lsp.status" => status(paths).map(Some),
        "ij-lsp.panel" => panel().map(Some),
        "ij-lsp.restart" => simple(paths, "重启服务端", &["restart"]).map(Some),
        "ij-lsp.restore" => simple(paths, "恢复内置服务端", &["restore"]).map(Some),
        "ij-lsp.clear-index" => simple(paths, "清理索引缓存", &["clear-index"]).map(Some),
        "ij-lsp.license" => license(paths).map(Some),
        "ij-lsp.license-login" => login(paths).map(Some),
        "ij-lsp.settings" => {
            host::open_settings(None)?;
            Ok(None)
        }
        other => Err(Error::NotFound(format!("没有这个命令：{other}"))),
    }
}

/// Reports what is running, as a notification.
///
/// Not a log tab: the desktop refuses those in a remote window before the call
/// ever reaches the server (`src/features/plugins/views/ptyBackend.ts`), and a
/// remote project is the normal case here — the proxy and the server both run
/// on the far machine. A notification travels the other way and works in both.
fn status(paths: &Paths) -> Result<String, Error> {
    // The plane is not started from `activate` — that runs on the host's own
    // runtime thread, where any `host::fetch` becomes a runtime inside a runtime
    // and takes openidea-server down with it. So this is the first moment the
    // switch can be honoured, and it means "start it when something asks".
    //
    // A task keeps the call alive while a cold daemon binds its port: waiting
    // inside a bare command would run into the 5-second budget instead.
    let mut progress = Progress::begin("IntelliJ LSP 状态");
    if settings::auto_start() {
        progress.note("正在启动控制面…");
        control::start(paths)?;
    }
    let raw = control::get(paths, "/status")?;
    let text = summarise(&raw)?;
    drop(progress);
    host::notify(NotificationLevel::Info, "IntelliJ LSP", &text);
    Ok(text)
}

/// Turns the control plane's status JSON into the few lines worth reading.
fn summarise(raw: &str) -> Result<String, Error> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| Error::Failed(format!("状态不是 JSON：{e}")))?;
    let text = |path: &[&str]| -> Option<String> {
        let mut node = &value;
        for key in path {
            node = node.get(*key)?;
        }
        node.as_str().map(str::to_owned)
    };
    let flag = |path: &[&str]| -> bool {
        let mut node = &value;
        for key in path {
            match node.get(*key) {
                Some(next) => node = next,
                None => return false,
            }
        }
        node.as_bool().unwrap_or(false)
    };

    let mut lines = Vec::new();
    if value.get("server").is_none() || !flag(&["server", "present"]) {
        lines.push("服务端还没装".to_owned());
    } else if !flag(&["server", "running"]) {
        lines.push("服务端没在运行".to_owned());
    } else {
        // The pid is a number in the JSON, not a string: reading it as one
        // silently produced an empty parenthesised group.
        let pid = value.get("server").and_then(|node| node.get("pid")).and_then(|node| node.as_u64());
        let version = text(&["server", "version"]).unwrap_or_default();
        let address = text(&["server", "address"]).unwrap_or_default();
        match pid {
            Some(pid) => lines.push(format!("服务端 {version} 在 {address} 上运行（pid {pid}）")),
            None => lines.push(format!("服务端 {version} 在 {address} 上运行")),
        }
    }
    let languages: Vec<String> = value
        .get("languages")
        .and_then(|list| list.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|item| {
                    let name = item.get("name")?.as_str()?;
                    let kind = item.get("kind")?.as_str().unwrap_or("missing");
                    Some(match kind {
                        "generated" => format!("{name} 已接管"),
                        "foreign" => format!("{name} 是手写的定义"),
                        _ => format!("{name} 没有定义"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if !languages.is_empty() {
        lines.push(format!("语言 {}", languages.join("，")));
    }
    if let Some(headline) = text(&["license", "headline"]) {
        lines.push(format!("许可 {headline}"));
    }
    if let Some(app) = text(&["app"]) {
        lines.push(format!("安装目录 {app}"));
    }
    Ok(lines.join("\n"))
}

/// Opens the plugin's own tool window instead of anything in a browser.
///
/// The window is the whole screen: status, licence, the action buttons and every
/// knob `ij-lsp` has. It is drawn by the IDE from `assets/panel.html` and talks
/// to the daemon through the plugin, which is why this works the same on a local
/// and on a remote project — no port has to be reachable from anywhere.
fn panel() -> Result<String, Error> {
    host::reveal_view(crate::panel::ID)?;
    Ok("已打开 IntelliJ LSP 面板".to_owned())
}

/// Puts the proxy in place, then lets it deploy the server and write the
/// language definitions.
///
/// The download is hundreds of megabytes, which is why this runs under a task:
/// the budget is renewed from the output loop instead of one long wait.
fn setup(paths: &Paths) -> Result<String, Error> {
    let mut progress = Progress::begin("IntelliJ LSP 配置");
    progress.phase(1, 4, "写入中转程序");
    let written = install::ensure(paths)?;
    progress.phase(2, 4, "部署 intellij-server 并写入语言定义");
    let output = run::run_streamed(proxy_command(paths, &["setup"]), &mut progress, "部署")?;

    progress.phase(3, 4, "启动控制面");
    control::start(paths)?;
    progress.phase(4, 4, "完成");

    let mut body = String::new();
    if written {
        body.push_str(&format!("中转程序已更新：{}\n", paths.binary_abs()));
    }
    let tail = run::last_lines(&output.stdout, 12);
    if !tail.is_empty() {
        body.push_str(&tail);
        body.push('\n');
    }
    body.push_str("重启 IDE（或重开窗口）后生效：语言定义只在启动时读一次。");
    host::notify(NotificationLevel::Info, "IntelliJ LSP 已配置", &body);
    Ok(body)
}

/// Runs a short action and reports how it went.
fn simple(paths: &Paths, title: &str, tail: &[&str]) -> Result<String, Error> {
    let mut progress = Progress::begin(title);
    progress.note(title);
    let output = run::run_streamed(proxy_command(paths, tail), &mut progress, title)?;
    let body = run::last_lines(&output.stdout, 10);
    host::notify(NotificationLevel::Info, title, &body);
    Ok(body)
}

/// Shows the licence, starting a trial when one is offered and none is active.
fn license(paths: &Paths) -> Result<String, Error> {
    let _ = control::start(paths);
    let status = control::get(paths, "/status")?;
    let parsed: serde_json::Value =
        serde_json::from_str(&status).map_err(|e| Error::Failed(format!("状态不是 JSON：{e}")))?;
    let license = parsed.get("license");
    let headline = license
        .and_then(|value| value.get("headline"))
        .and_then(|value| value.as_str())
        .unwrap_or("许可状态未知")
        .to_owned();
    let needs = license
        .and_then(|value| value.get("needsActivation"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    if needs {
        // A trial nobody starts would leave the server answering nothing, which
        // looks exactly like a broken install; offer it instead of waiting.
        match control::post(paths, "/actions/license-trial", None) {
            Ok(_) => {}
            Err(error) => host::notify(NotificationLevel::Warning, "试用没启动", &error.to_string()),
        }
    }
    host::notify(NotificationLevel::Info, "IntelliJ LSP 许可", &headline);
    Ok(headline)
}

/// Starts the JetBrains sign-in in an interactive terminal.
///
/// `license login` prints a URL and then waits for the code the page shows, so
/// it needs a place to type — a log tab would do, but those do not exist in a
/// remote window, and a remote project is exactly where an unlicensed server
/// shows up as "the language server does nothing". A terminal tab is opened in
/// both cases.
fn login(paths: &Paths) -> Result<String, Error> {
    if host::fs::stat(&paths.binary()).is_err() {
        let hint = format!(
            "中转程序还没部署到 {}。先运行「IntelliJ LSP: 配置并启用」，它会下载服务端、写好语言定义并启动。",
            paths.app_abs
        );
        host::notify(NotificationLevel::Warning, "IntelliJ LSP", &hint);
        return Ok(hint);
    }
    let (program, args) = command_line(paths, &["license", "login"]);
    host::open_terminal("JetBrains 登录", program, &args)?;
    let hint = "在打开的终端里打开它给出的链接，把页面上的码粘回去。".to_owned();
    host::notify(NotificationLevel::Info, "IntelliJ LSP 登录", &hint);
    Ok(hint)
}

/// How to run `ij-lsp <tail>` on this platform, as a command ready to start.
///
/// Never wrap this in another shell: the string below is already the `bash -c`
/// invocation, and a second wrap makes the inner shell read the inherited stdin
/// and block, which looks like a slow deploy that never reports anything.
fn proxy_command(paths: &Paths, tail: &[&str]) -> Command {
    let (program, args) = command_line(paths, tail);
    let mut command = Command::new(program);
    for arg in &args {
        command = command.arg(arg.as_str());
    }
    command
}

/// The same invocation as (program, args), for the log tab which keeps them apart.
///
/// Unix passes the proxy as `$1` to `bash`; Windows builds one quoted `cmd /C`
/// line, because `cmd` has no positional arguments worth juggling.
fn command_line(paths: &Paths, tail: &[&str]) -> (&'static str, Vec<String>) {
    let binary = paths.binary_abs();
    let app = paths.app_abs.clone();
    let settings = paths.settings_abs();
    if cfg!(windows) {
        let mut line = format!("\"{binary}\" --app-dir \"{app}\" --settings \"{settings}\"");
        for arg in tail {
            line.push(' ');
            line.push_str(arg);
        }
        ("cmd", vec!["/C".to_owned(), line])
    } else {
        // `"$@"` after a `shift 3` is plain POSIX and does not depend on how many
        // arguments the caller happens to pass; the earlier `${@:4}` form silently
        // produced an empty tail when the count did not line up.
        let mut args = vec![
            "-c".to_owned(),
            "bin=$1; app=$2; settings=$3; shift 3; exec \"$bin\" --app-dir \"$app\" --settings \"$settings\" \"$@\""
                .to_owned(),
            "ij-lsp".to_owned(),
            binary,
            app,
            settings,
        ];
        args.extend(tail.iter().map(|value| (*value).to_owned()));
        ("bash", args)
    }
}
