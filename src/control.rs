//! Talking to `ij-lsp`'s control plane.
//!
//! The plugin does not reimplement any deployment step: it starts `ij-lsp serve`
//! once and then asks that HTTP surface what to show and what to do. Keeping one
//! implementation means a report from the IDE and a report from a terminal can
//! never disagree.

use openidea_plugin::{host, Error, HttpRequest, HttpResponse};

use crate::paths::Paths;

/// Long enough for a status call behind a slow disk; the actions that download
/// the server report progress through a task instead of one long request.
const TIMEOUT_MS: u32 = 120_000;

fn token(paths: &Paths) -> Result<String, Error> {
    let text = host::fs::read_file(&paths.token())?;
    let text = text.trim().to_owned();
    if text.len() < 16 {
        return Err(Error::Failed("控制面的 token 文件是空的".to_owned()));
    }
    Ok(text)
}

fn call(paths: &Paths, method: &str, path: &str, body: Option<String>) -> Result<HttpResponse, Error> {
    let token = token(paths)?;
    let mut request = HttpRequest {
        method: method.to_owned(),
        url: format!("{}{path}", paths.base_url()?),
        headers: Vec::new(),
        body: body.map(String::into_bytes),
        timeout_ms: Some(TIMEOUT_MS),
    };
    request = request.header("Authorization", &format!("Bearer {token}"));
    if request.body.is_some() {
        request = request.header("Content-Type", "application/json");
    }
    host::fetch(&request)
}

/// Whether the control plane answers at all.
pub fn alive(paths: &Paths) -> bool {
    matches!(call(paths, "GET", "/status", None), Ok(response) if response.status == 200)
}

pub fn get(paths: &Paths, path: &str) -> Result<String, Error> {
    let response = call(paths, "GET", path, None)?;
    ok(response)
}

pub fn post(paths: &Paths, path: &str, body: Option<String>) -> Result<String, Error> {
    let response = call(paths, "POST", path, body)?;
    ok(response)
}

/// `PATCH` — the verb the settings endpoint uses for "change these keys only".
pub fn patch(paths: &Paths, path: &str, body: String) -> Result<String, Error> {
    let response = call(paths, "PATCH", path, Some(body))?;
    ok(response)
}

fn ok(response: HttpResponse) -> Result<String, Error> {
    let text = response.text();
    if (200..300).contains(&response.status) {
        return Ok(text);
    }
    let detail = text.trim();
    Err(Error::Failed(if detail.is_empty() {
        format!("控制面返回 {}", response.status)
    } else {
        format!("{}（HTTP {}）", detail, response.status)
    }))
}

/// The proxy build the running control plane reports, if it answers.
fn running_version(paths: &Paths) -> Option<String> {
    let text = get(paths, "/status").ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value.get("proxyVersion")?.as_str().map(str::to_owned)
}

/// Stops the control plane: term, then force once the polite ask expires.
///
/// The pid is looked up from the file the proxy leaves beside its port; an older
/// proxy wrote no such file, so `/proc` is scanned for the same command line as a
/// fallback. Both are needed: the file is exact, the scan still finds a plane
/// started before the file existed.
fn stop(paths: &Paths) -> Result<(), Error> {
    let pid_file = crate::paths::join(&paths.app_abs, "control.pid");
    let pid = host::fs::read_file(&pid_file)
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| text.chars().all(|c| c.is_ascii_digit()) && !text.is_empty())
        .or_else(|| scan_pid(paths));
    let Some(pid) = pid else {
        return Ok(());
    };
    if paths.windows {
        let _ = crate::install::shell(&format!("taskkill /PID {pid} /F >nul 2>&1"), &[]);
    } else {
        let _ = crate::install::shell("kill -TERM -- \"$1\" 2>/dev/null || true", &[pid.clone()]);
    }
    for _ in 0..32 {
        if !alive(paths) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    if !paths.windows {
        let _ = crate::install::shell("kill -KILL -- \"$1\" 2>/dev/null || true", &[pid]);
    }
    if alive(paths) {
        return Err(Error::Failed("控制面停不下来，重开窗口后再试".to_owned()));
    }
    Ok(())
}

/// Finds the control plane through `/proc` when no pid file exists.
fn scan_pid(paths: &Paths) -> Option<String> {
    if paths.windows {
        return None;
    }
    // `cmdline` separates arguments with NULs, so a pattern containing a space
    // never matches as-is; turn them into spaces first. The scanning shell has
    // both words in its own command line, so it has to skip itself.
    let script = r#"app=$1; self=$$
for p in /proc/[0-9]*; do
  case "$p" in /proc/"$self") continue;; esac
  c=$(tr "\0" " " < "$p/cmdline" 2>/dev/null) || continue
  case "$c" in *--app-dir\ "$app"\ *serve*) basename "$p"; break;; esac
done"#;
    let output = crate::install::shell(script, &[paths.app_abs.clone()]).ok()?;
    let pid = output.stdout.trim().to_owned();
    (!pid.is_empty()).then_some(pid)
}

/// Starts `ij-lsp serve` detached and waits until it answers.
///
/// It has to outlive this call and this window: it holds no per-window state,
/// and the IDE keeps asking it for status after the window that started it is
/// gone.
///
/// A plane left over from an older build is replaced rather than reused. It is
/// the only process that decides which address the panel URL names, so keeping a
/// stale one alive is exactly how a remote window ends up pointed at loopback
/// with nothing on screen to explain why.
pub fn start(paths: &Paths) -> Result<(), Error> {
    if alive(paths) {
        let running = running_version(paths);
        let mine = env!("CARGO_PKG_VERSION");
        if running.as_deref() == Some(mine) {
            return Ok(());
        }
        stop(paths)?;
    }
    launch(paths)?;
    // Binding a loopback port takes a moment; the proxy is a native program.
    for _ in 0..40 {
        if alive(paths) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    // A previous session can leave the port bound. Saying "it did not answer"
    // sends the user looking for a timeout that never happened, so name the real
    // cause when the log shows one.
    let hint = host::fs::read_file(&paths.log_file())
        .ok()
        .map(|text| crate::run::last_lines(&text, 3))
        .filter(|tail| !tail.is_empty())
        .map(|tail| format!("：{tail}"))
        .unwrap_or_else(|| format!("，看 {}", paths.log_file()));
    Err(Error::Failed(format!("控制面没有应答{hint}")))
}

/// Starts the daemon and returns at once, without waiting for its port.
///
/// The panel cannot afford [`start`]: a view event has a 5-second budget, and
/// waiting for a cold daemon eats most of it before the first screen is drawn.
/// So it launches here, answers "starting", and asks again — the page retries.
pub fn launch(paths: &Paths) -> Result<(), Error> {
    if alive(paths) {
        return Ok(());
    }
    if !host::fs::stat(&paths.binary()).map(|stat| stat.size > 0).unwrap_or(false) {
        return Err(Error::NotFound(format!("{} 还没有部署，先运行「配置并启用」", paths.binary_abs())));
    }
    let binary = paths.binary_abs();
    let app = paths.app_abs.clone();
    let settings = paths.settings_abs();
    let log = crate::paths::join(&paths.app_abs, "control.out");
    // Starting it needs a shell: the plugin host kills every child it starts
    // when the call returns, so a detached grandchild is the only way to have a
    // process outlive the request.
    // The proxy cannot tell that this IDE is remote: the wasm host filters the
    // environment, so `SSH_CONNECTION` never reaches it. The plugin can — a
    // remote project's plugins are pushed into `remote-plugins` — so say so
    // explicitly and let the proxy bind an address the desktop can open. Without
    // this the panel URL is loopback, which on the desktop is the desktop itself.
    let remote = paths.remote;
    let (program, args) = if paths.windows {
        (
            "cmd",
            vec![
                "/C".to_owned(),
                format!("start \"\" /B \"{binary}\" --app-dir \"{app}\" --settings \"{settings}\" serve >>\"{log}\" 2>&1"),
            ],
        )
    } else {
        (
            "bash",
            vec![
                "-c".to_owned(),
                "setsid nohup \"$1\" --app-dir \"$2\" --settings \"$3\" serve >>\"$4\" 2>&1 </dev/null &".to_owned(),
                "ij-lsp".to_owned(),
                binary.clone(),
                app.clone(),
                settings.clone(),
                log.clone(),
            ],
        )
    };
    let mut command = openidea_plugin::host::Command::new(program);
    for arg in &args {
        command = command.arg(arg.as_str());
    }
    if remote {
        command = command.env("IJ_LSP_REMOTE", "1");
    }
    openidea_plugin::host::run_captured(&command, None, None, None)?;
    Ok(())
}

/// Where the control plane says it is, without asking it.
///
/// Reads the files the proxy publishes and nothing else — no socket, no name
/// lookup — because this feeds the status item's tooltip inside `activate`,
/// which the host runs on its own runtime thread: a `host::fetch` there is a
/// runtime inside a runtime and takes the whole server down.
pub fn published_url(paths: &Paths) -> String {
    match paths.control_port() {
        Some(port) => format!("http://{}:{port}", paths.published_host()),
        None => "控制面还没启动过".to_owned(),
    }
}
