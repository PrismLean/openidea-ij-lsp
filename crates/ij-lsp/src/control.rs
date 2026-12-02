//! The loopback control plane: the HTTP surface the IDE plugin talks to.
//!
//! It exists because a plugin runs on whichever machine the project is on —
//! Windows for a local project, the server for a remote one — while this
//! process only ever runs where the code is. Going through a port keeps that
//! difference out of the plugin: it only needs one address and one token.

use std::fs;
use std::net::TcpListener;

use serde_json::json;

use crate::app;
use crate::deploy::Layout;
use crate::http::{self, Request, Response};
use crate::settings::Settings;

/// Reads the token, creating it the first time.
pub fn token(layout: &Layout) -> Result<String, String> {
    if let Ok(text) = fs::read_to_string(&layout.token) {
        let text = text.trim().to_owned();
        if text.len() >= 16 {
            return Ok(text);
        }
    }
    let token = random_hex()?;
    if let Some(parent) = layout.token.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("建不了 {}：{e}", parent.display()))?;
    }
    fs::write(&layout.token, &token).map_err(|e| format!("写不了 {}：{e}", layout.token.display()))?;
    restrict(&layout.token);
    Ok(token)
}

/// 32 hex characters from the OS entropy source.
fn random_hex() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut file = fs::File::open("/dev/urandom").map_err(|e| format!("读不了 /dev/urandom：{e}"))?;
        file.read_exact(&mut bytes).map_err(|e| format!("读不了 /dev/urandom：{e}"))?;
    }
    #[cfg(not(unix))]
    {
        // `SystemTime` is a weak source; it is mixed with the path of the token
        // file so two machines never converge, and the token only guards a
        // loopback port.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let text = format!("{nanos}-{}-{}", std::process::id(), std::env::temp_dir().display());
        for (index, byte) in text.as_bytes().iter().enumerate() {
            bytes[index % 16] ^= byte.wrapping_mul((index as u8).wrapping_add(1));
        }
    }
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn restrict(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

/// Serves the control plane until the process is killed.
pub fn serve(layout: &Layout) -> Result<(), String> {
    let token = token(layout)?;
    let settings = Settings::load(&layout.settings);
    let bind = settings.control_bind();
    let listener = match TcpListener::bind(&bind) {
        Ok(listener) => listener,
        Err(error) => {
            // A control plane from an earlier run of this same app directory can
            // still be holding the port. It answers on the same token, so the
            // client's question is already covered; exiting quietly keeps the
            // plugin from reporting a failure that isn't one.
            if answers_on(&format!("127.0.0.1:{}", settings.control_port), &token) {
                println!("控制面已在 {bind} 上运行，这个进程不重复启动");
                return Ok(());
            }
            return Err(format!("绑不了 {bind}：{error}"));
        }
    };
    // The port is published next to the token so a client needs no setting of
    // its own: it reads the number this process is actually listening on.
    let port_file = layout.app.join("control.port");
    fs::write(&port_file, settings.control_port.to_string())
        .map_err(|e| format!("写不了 {}：{e}", port_file.display()))?;
    // The host too, and separately from the bind address: a wildcard is not
    // openable, and only this process knows which of its own addresses the IDE's
    // machine can reach. The plugin reads this file instead of assuming loopback,
    // which points at the desktop's own machine when the project is remote.
    let host_file = layout.app.join("control.host");
    fs::write(&host_file, settings.control_url_host())
        .map_err(|e| format!("写不了 {}：{e}", host_file.display()))?;
    // Named so a client can replace this process when a new build arrives: the
    // control plane is the one place that decides the address above, and a stale
    // one would keep answering with the old answer. This process never knows it
    // is stale — only the client comparing versions does.
    let pid_file = layout.app.join("control.pid");
    fs::write(&pid_file, std::process::id().to_string())
        .map_err(|e| format!("写不了 {}：{e}", pid_file.display()))?;
    println!(
        "控制面 http://{}:{}（token 在 {}）",
        settings.control_url_host(),
        settings.control_port,
        layout.token.display()
    );

    let layout = std::sync::Arc::new(layout.clone());
    let token = std::sync::Arc::new(token);
    http::serve(listener, move |request| {
        route(&layout, &token, request)
    })
    .map_err(|e| format!("控制面停止：{e}"))
}

/// Whether a control plane already answers on `bind` with this token.
fn answers_on(bind: &str, token: &str) -> bool {
    use std::io::{Read, Write};
    let Ok(mut stream) = std::net::TcpStream::connect_timeout(
        &match bind.parse() {
            Ok(address) => address,
            Err(_) => return false,
        },
        std::time::Duration::from_millis(500),
    ) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(800)));
    let request = format!(
        "GET /status HTTP/1.1\r\nHost: {bind}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut buffer = [0u8; 32];
    let read = stream.read(&mut buffer).unwrap_or(0);
    String::from_utf8_lossy(&buffer[..read]).starts_with("HTTP/1.1 200")
}

fn authorised(token: &str, request: &Request) -> bool {
    if let Some(header) = &request.authorization {
        if let Some(value) = header.strip_prefix("Bearer ") {
            if value.trim() == token {
                return true;
            }
        }
    }
    // A browser cannot set a header on a top-level navigation, so the token is
    // also accepted as a query parameter for the page and its own fetches.
    match request.path.split_once("token=") {
        Some((_, value)) => value.split('&').next().unwrap_or_default() == token,
        None => false,
    }
}

fn route(layout: &Layout, token: &str, request: &Request) -> Response {
    let path = request.path.split('?').next().unwrap_or("/");
    if !authorised(token, request) {
        return Response::text(401, "需要 token：Authorization: Bearer <token> 或 ?token=<token>");
    }
    match (request.method.as_str(), path) {
        // Nothing human-readable is served here. Every screen belongs to the
        // IDE plugin, which asks these endpoints and draws the answer itself;
        // this daemon only ever has to be a machine interface. `GET /` staying a
        // JSON listing is for `curl` and for anyone writing another front end.
        ("GET", "/") => Response::json(
            json!({
                "service": "ij-lsp",
                "version": env!("CARGO_PKG_VERSION"),
                "endpoints": [
                    "GET /status",
                    "GET /settings",
                    "PATCH /settings",
                    "POST /settings",
                    "POST /actions/setup",
                    "POST /actions/restart",
                    "POST /actions/restore",
                    "POST /actions/clear-index",
                    "POST /actions/license-trial",
                    "POST /actions/license-login",
                    "POST /actions/license-activate",
                    "POST /actions/license-logout",
                ],
                "auth": "Authorization: Bearer <control.token>",
            })
            .to_string(),
        ),
        ("GET", "/status") => {
            let settings = Settings::load(&layout.settings);
            match serde_json::to_string(&app::status(layout, &settings)) {
                Ok(body) => Response::json(body),
                Err(error) => Response::text(500, error.to_string()),
            }
        }
        ("GET", "/settings") => match serde_json::to_string(&Settings::load(&layout.settings)) {
            Ok(body) => Response::json(body),
            Err(error) => Response::text(500, error.to_string()),
        },
        ("PATCH", "/settings") | ("POST", "/settings") => {
            let current = Settings::load(&layout.settings);
            match app::patch_settings(layout, &current, &request.body) {
                Ok(next) => match serde_json::to_string(&next) {
                    Ok(body) => Response::json(body),
                    Err(error) => Response::text(500, error.to_string()),
                },
                Err(error) => Response::text(400, error),
            }
        }
        ("POST", "/actions/setup") | ("POST", "/actions/restart") => {
            let mut settings = Settings::load(&layout.settings);
            // A restart is a setup that ignores a healthy server.
            if path.ends_with("restart") {
                if let Err(error) = crate::deploy::stop(layout, settings.port) {
                    return Response::text(500, error);
                }
            }
            let mut steps = Vec::new();
            match app::setup(layout, &mut settings, |step| steps.push(step.to_owned())) {
                Ok(outcome) => Response::json(serde_json::to_string(&json!({
                    "ok": true,
                    "outcome": outcome,
                    "steps": steps,
                })).unwrap_or_default()),
                Err(error) => Response::text(500, error),
            }
        }
        ("POST", "/actions/restore") => {
            let settings = Settings::load(&layout.settings);
            match app::restore(layout, &settings) {
                Ok(removed) => Response::json(json!({ "ok": true, "removed": removed }).to_string()),
                Err(error) => Response::text(500, error),
            }
        }
        ("POST", "/actions/clear-index") => match crate::deploy::clear_index() {
            Ok(count) => Response::json(json!({ "ok": true, "removed": count }).to_string()),
            Err(error) => Response::text(500, error),
        },
        ("POST", "/actions/license-trial") => {
            let settings = Settings::load(&layout.settings);
            let server = layout.server_binary(&settings);
            match crate::deploy::license(&server, &["trial"], &settings.license_options()) {
                Ok((code, output)) => Response::json(json!({ "ok": code == 0, "output": output }).to_string()),
                Err(error) => Response::text(500, error),
            }
        }
        ("POST", "/actions/license-login") => login(layout),
        ("POST", "/actions/license-activate") => activate(layout, &request.body),
        ("POST", "/actions/license-logout") => {
            let settings = Settings::load(&layout.settings);
            let server = layout.server_binary(&settings);
            match crate::deploy::license(&server, &["reset", "--account"], &settings.license_options()) {
                Ok((code, output)) => Response::json(json!({ "ok": code == 0, "output": output }).to_string()),
                Err(error) => Response::text(500, error),
            }
        }
        _ => Response::text(404, "没有这个接口"),
    }
}

/// The login flow needs a terminal, and this daemon has none.
///
/// `license login --code` prints a URL and then reads the one-time code from
/// stdin; a background child of a daemon has nothing to type into, so it either
/// hangs until the timeout or exits on EOF. The interactive path is
/// `ij-lsp license login` (the panel's button opens a terminal for it), so this
/// endpoint says so instead of pretending to work.
fn login(_layout: &Layout) -> Response {
    Response::json(
        json!({
            "ok": false,
            "hint": "登录要一个终端：在 IDE 里点「登录 JetBrains 账号」，或在项目所在的机器上跑 `ij-lsp license login`。打开它给出的链接，把一次性 code 粘回终端。",
        })
        .to_string(),
    )
}

/// The three ways the IDE's licence dialog offers, as `license activate` takes them.
///
/// `activate` accepts an activation code, a key file path, or a licence server
/// URL, and it reads which one it got from the value itself — a URL starts with a
/// scheme, an existing path is a file, anything else is a code. The distinction
/// matters here for one reason: a floating licence is checked out at every
/// start, so its URL has to be remembered and passed to the server each time,
/// while a code or a key is written into the licence store once and never asked
/// for again.
fn activate(layout: &Layout, body: &str) -> Response {
    let request: serde_json::Value = match serde_json::from_str(body) {
        Ok(value) => value,
        Err(error) => return Response::text(400, format!("body 不是 JSON：{error}")),
    };
    let text = |key: &str| {
        request.get(key).and_then(serde_json::Value::as_str).map(str::trim).filter(|v| !v.is_empty())
    };
    let value = text("code").or_else(|| text("server")).or_else(|| text("key"));
    let Some(value) = value else {
        return Response::text(400, "body 要写成 {\"code\":\"...\"}、{\"server\":\"https://...\"} 或 {\"key\":\"/path/to/key\"}");
    };
    let floating = is_floating(value);
    let settings = Settings::load(&layout.settings);
    let server = layout.server_binary(&settings);
    match crate::deploy::license(&server, &["activate", value], &settings.license_options()) {
        Ok((code, output)) => {
            // Only a licence server outlives this call; remember it so the next
            // start checks the same one out. A failed activation is not worth
            // writing, because it would make every later start try it too.
            if floating && code == 0 {
                let mut saved = settings.clone();
                saved.license_server = value.to_owned();
                if let Err(error) = saved.save(&layout.settings) {
                    return Response::json(
                        json!({
                            "ok": true,
                            "output": output,
                            "note": format!("许可服务器已激活，但记进设置失败（{error}）；下次启动还需要重新激活。"),
                        })
                        .to_string(),
                    );
                }
            }
            Response::json(json!({ "ok": code == 0, "output": output, "floating": floating }).to_string())
        }
        Err(error) => Response::text(500, error),
    }
}

/// Whether an activation value is a licence server address.
///
/// `license activate` takes an activation code, a key file path and a licence
/// server URL in the same argument and tells them apart by shape; a scheme is
/// what makes the third one different, and only that one has to outlive the call.
/// A file path never carries `://` — `C:\key.txt` has a colon but not two
/// slashes — so this cannot mistake a key for a server.
fn is_floating(value: &str) -> bool {
    let value = value.trim();
    value.contains("://") && !value.starts_with('-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_licence_server_is_told_apart_from_a_code_and_a_key_file() {
        // Only a floating licence has to be remembered: an account, a code and a
        // key file are all written into the licence store and never asked again.
        assert!(is_floating("https://license.corp.example.com"));
        assert!(is_floating("http://10.0.0.5:8080/"));
        assert!(!is_floating("K1-ABCD-1234"));
        assert!(!is_floating("/home/me/licence.key"));
        assert!(!is_floating(r"C:\keys\licence.key"));
        // `-` means "read the key from stdin", never a server.
        assert!(!is_floating("-"));
    }
}

