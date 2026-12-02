//! The plugin's own screen: everything the user needs to see and change, drawn
//! by the IDE instead of by a browser.
//!
//! The daemon serves only endpoints (`crates/ij-lsp/src/control.rs`); this side
//! owns the whole presentation. That split is what makes both deployment shapes
//! behave the same: the page runs wherever the plugin runs, and the plugin's
//! `host::fetch` leaves from the same machine as the daemon — no port opened to
//! the network, no `file://` page, no browser to find.
//!
//! The frame the IDE gives us is sandboxed: no network, no IDE API, only
//! `openidea.postMessage` out and `openidea.onMessage` in. So every request
//! arrives here as JSON, is answered by asking the daemon, and the answer is
//! posted back as JSON.

use openidea_plugin::views::{Body, View};
use openidea_plugin::{host, Error, Invocation};

use crate::commands;
use crate::control;
use crate::paths::Paths;
use crate::progress::Progress;

/// The view id, reused by the page's messages and by the command that reveals it.
pub const ID: &str = "panel";

/// Kept in `assets/` so it stays editable as a page rather than as a string.
const HTML: &str = include_str!("../assets/panel.html");

pub fn render() -> View {
    View::new(Body::Html(HTML.to_owned()))
}

/// One message from the page.
pub fn handle(paths: &Paths, message: &str, ctx: &Invocation) -> Result<(), Error> {
    let request: serde_json::Value = match serde_json::from_str(message) {
        Ok(value) => value,
        // The frame is ours, so a message that is not JSON is a bug; say so in
        // the page's log instead of failing the (invisible) call.
        Err(error) => return fail(&format!("看不懂页面的请求：{error}")),
    };
    // A view event gets the same short budget as a command, and "configure" here
    // can download a few hundred megabytes. A task raises the ceiling and every
    // note renews it, which is the difference between finishing and timing out
    // with nothing on screen.
    let mut progress = Progress::begin("IntelliJ LSP");
    let result = match request.get("type").and_then(serde_json::Value::as_str) {
        Some("load") => load(paths, &mut progress),
        Some("save") => save(paths, &request, &mut progress),
        Some("action") => act(paths, &request, ctx, &mut progress),
        other => fail(&format!("没有这种请求：{}", other.unwrap_or("（空）"))),
    };
    drop(progress);
    result
}

fn send(payload: &serde_json::Value) {
    // Posting to a frame that has just been closed is not an error worth
    // surfacing: nobody is left to read it.
    let _ = host::post_view_message(ID, &payload.to_string());
}

fn busy(text: &str) {
    send(&serde_json::json!({ "type": "busy", "text": text }));
}

fn done(text: &str) {
    send(&serde_json::json!({ "type": "done", "text": text }));
}

fn fail(text: &str) -> Result<(), Error> {
    send(&serde_json::json!({ "type": "error", "text": text }));
    Ok(())
}

/// The daemon is started here rather than in `activate`: that runs on the host's
/// own runtime thread, where any network call takes the whole server down.
fn ensure(paths: &Paths) -> Result<(), Error> {
    control::start(paths)
}

/// Waits for the daemon, but only long enough for a view event to survive.
///
/// A cold daemon needs a second or two to bind its port; blocking on
/// [`control::start`] would spend the whole 5-second budget before the first
/// screen is drawn. So this waits about two seconds and then says "starting",
/// and the page asks again — the retry is cheap because it hits a warm port.
fn wait_for_daemon(paths: &Paths, progress: &mut Progress) -> Result<bool, Error> {
    if control::alive(paths) {
        return Ok(true);
    }
    control::launch(paths)?;
    for _ in 0..8 {
        progress.note("正在启动控制面…");
        std::thread::sleep(std::time::Duration::from_millis(250));
        if control::alive(paths) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn load(paths: &Paths, progress: &mut Progress) -> Result<(), Error> {
    match wait_for_daemon(paths, progress) {
        Ok(true) => {}
        Ok(false) => {
            send(&serde_json::json!({ "type": "waiting", "text": "正在启动控制面…" }));
            return Ok(());
        }
        Err(error) => return fail(&format!("控制面没起来：{error}")),
    }
    let status = match control::get(paths, "/status") {
        Ok(raw) => raw,
        Err(error) => return fail(&format!("读不到状态：{error}")),
    };
    let settings = match control::get(paths, "/settings") {
        Ok(raw) => raw,
        Err(error) => return fail(&format!("读不到设置：{error}")),
    };
    let parse = |raw: &str, what: &str| -> Result<serde_json::Value, Error> {
        serde_json::from_str(raw).map_err(|e| Error::Failed(format!("{what}不是 JSON：{e}")))
    };
    send(&serde_json::json!({
        "type": "state",
        "status": parse(&status, "状态")?,
        "settings": parse(&settings, "设置")?,
    }));
    Ok(())
}

fn save(paths: &Paths, request: &serde_json::Value, progress: &mut Progress) -> Result<(), Error> {
    let body = match request.get("settings") {
        Some(value) => value.to_string(),
        None => return fail("保存请求里没有设置项"),
    };
    busy("正在保存设置…");
    if !wait_for_daemon(paths, progress)? {
        return fail("控制面还没起来，稍等一下再点保存");
    }
    match control::patch(paths, "/settings", body) {
        Ok(_) => {
            done("设置已保存。改了端口、堆或导入开关的话，点「配置并启用」让服务端按新设置重启。");
            load(paths, progress)
        }
        Err(error) => fail(&format!("保存失败：{error}")),
    }
}

/// Actions reuse the command implementations instead of calling the same
/// endpoints over HTTP: those already run under a task, so a 390 MB download or
/// a Gradle re-import keeps renewing the budget instead of being cut off.
fn act(paths: &Paths, request: &serde_json::Value, ctx: &Invocation, progress: &mut Progress) -> Result<(), Error> {
    let name = request.get("name").and_then(serde_json::Value::as_str).unwrap_or_default();
    let typed = request.get("value").and_then(serde_json::Value::as_str).unwrap_or_default().trim().to_owned();
    let (command, label) = match name {
        "setup" => ("ij-lsp.setup", "正在配置并启用…"),
        "restart" => ("ij-lsp.restart", "正在重启服务端…"),
        "clear-index" => ("ij-lsp.clear-index", "正在清理索引…"),
        "restore" => ("ij-lsp.restore", "正在恢复内置服务端…"),
        "login" => ("ij-lsp.license-login", "正在打开登录…"),
        "trial" => ("", "正在开始试用…"),
        // The two typed ways to activate. A code and a licence server go through
        // the same endpoint, which tells them apart by shape: only a URL has to
        // survive the activation, because a floating licence is checked out again
        // at every start.
        "activate-code" => ("", "正在激活…"),
        "activate-server" => ("", "正在连许可证服务器…"),
        other => return fail(&format!("没有这个操作：{other}")),
    };
    busy(label);
    let result = match name {
        "trial" => start_trial(paths),
        "activate-code" if !typed.is_empty() => activate(paths, "code", &typed),
        "activate-server" if !typed.is_empty() => activate(paths, "server", &typed),
        "activate-code" | "activate-server" => Err(Error::Invalid("先填入要激活用的值".to_owned())),
        _ => commands::run(command, paths, ctx).map(|_| String::new()),
    };
    match result {
        Ok(text) => {
            if !text.trim().is_empty() {
                done(&text);
            } else {
                done("好了。");
            }
            load(paths, progress)
        }
        Err(error) => fail(&format!("{label}失败：{error}")),
    }
}

/// Sends a typed activation to the daemon, which decides what the value is.
fn activate(paths: &Paths, key: &str, value: &str) -> Result<String, Error> {
    ensure(paths)?;
    let body = serde_json::json!({ key: value }).to_string();
    let raw = control::post(paths, "/actions/license-activate", Some(body))?;
    let parsed: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| Error::Failed(format!("激活接口返回的不是 JSON：{e}")))?;
    if parsed.get("ok").and_then(serde_json::Value::as_bool).unwrap_or(false) {
        let mut text = String::from("已激活。");
        // A licence server is remembered so the next start checks it out again;
        // saying so is the difference between "it worked" and "it will still work
        // after a restart".
        if parsed.get("floating").and_then(serde_json::Value::as_bool).unwrap_or(false) {
            text.push_str("许可证服务器地址已记下，以后每次启动都会向它申领。");
        }
        if let Some(note) = parsed.get("note").and_then(serde_json::Value::as_str) {
            text.push(' ');
            text.push_str(note);
        }
        Ok(text)
    } else {
        let output = parsed.get("output").and_then(serde_json::Value::as_str).unwrap_or_default();
        Err(Error::Failed(if output.trim().is_empty() { raw } else { output.to_owned() }))
    }
}

fn start_trial(paths: &Paths) -> Result<String, Error> {
    ensure(paths)?;
    let raw = control::post(paths, "/actions/license-trial", None)?;
    let value: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| Error::Failed(format!("试用接口返回的不是 JSON：{e}")))?;
    if value.get("ok").and_then(serde_json::Value::as_bool).unwrap_or(false) {
        Ok("试用已开始。".to_owned())
    } else {
        let output = value.get("output").and_then(serde_json::Value::as_str).unwrap_or_default();
        Err(Error::Failed(if output.trim().is_empty() { raw } else { output.to_owned() }))
    }
}
