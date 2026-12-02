//! Where things are, on either platform.
//!
//! The plugin runs wherever the *project* runs — the desktop for a local
//! project, the remote machine for a remote one — so every path here is derived
//! from that machine and never passed in from the other side.

use openidea_plugin::{host, Error};

/// Where the user may move the install directory to.
pub const APP_KEY: &str = "ijLsp.appDir";

#[derive(Clone)]
pub struct Paths {
    /// How the host's file calls spell it: `~/…`, which its own grants match.
    pub app: String,
    /// How a command line spells it: absolute, because no shell expands `~`
    /// inside a quoted argument.
    pub app_abs: String,
    pub windows: bool,
    /// Whether the IDE that runs us is on another machine.
    ///
    /// A remote project's plugins are pushed into `remote-plugins`; a local install
    /// sits in the desktop's own plugin folder. The proxy cannot see this — the wasm
    /// host hands it a filtered environment — so the plugin has to say it.
    pub remote: bool,
}

impl Paths {
    pub fn discover() -> Result<Self, Error> {
        let plugin_dir = host::fs::plugin_dir().unwrap_or_default();
        let windows = cfg!(windows) || looks_windows(&plugin_dir);
        // See the `remote` field: `remote-plugins` is where the desktop pushes a
        // plugin for a project that lives on another machine.
        let remote = plugin_dir.replace('\\', "/").contains("/remote-plugins/");
        let home = home_dir(windows)?;
        // A user who moved the install directory gets it honoured; otherwise it
        // sits beside the home directory so every account has exactly one.
        let override_dir = host::setting_string(APP_KEY).unwrap_or_default();
        let app_abs = if override_dir.trim().is_empty() {
            join(&home, ".openidea-ij-lsp")
        } else {
            let dir = override_dir.trim().replace('\\', "/");
            if !(dir.starts_with('/') || looks_windows(&dir)) {
                return Err(Error::Invalid(format!("安装目录要是绝对路径，现在是 `{dir}`")));
            }
            dir.trim_end_matches('/').to_owned()
        };
        Ok(Self { app: spell_home(&home, &app_abs), app_abs, windows, remote })
    }

    pub fn binary_abs(&self) -> String {
        join(&join(&self.app_abs, "bin"), program())
    }

    pub fn binary(&self) -> String {
        join(&join(&self.app, "bin"), program())
    }

    pub fn settings_abs(&self) -> String {
        join(&self.app_abs, "settings.json")
    }

    pub fn token(&self) -> String {
        join(&self.app, "control.token")
    }

    pub fn port(&self) -> String {
        join(&self.app, "control.port")
    }

    /// Where the control plane's own stdout/stderr go.
    pub fn log_file(&self) -> String {
        join(&self.app, "control.out")
    }

    /// The port the running control plane published.
    ///
    /// `None` before the first `serve`: the number is only known once a process
    /// actually bound it, so the file is the announcement, not a setting.
    pub fn control_port(&self) -> Option<u16> {
        let text = host::fs::read_file(&self.port()).ok()?;
        text.trim().parse().ok()
    }

    /// Where this plugin reaches the daemon: always loopback.
    ///
    /// The plugin runs on the same machine as `ij-lsp` — for a remote project the
    /// host pushes it to the server, which is exactly where the daemon lives — so
    /// loopback is both correct and the narrowest grant (`net:127.0.0.1`). The
    /// address a *browser* would need is a different question with a different
    /// answer, and nothing here asks it any more: the panel is rendered by the
    /// IDE and talks through this plugin.
    pub fn base_url(&self) -> Result<String, Error> {
        match self.control_port() {
            Some(port) => Ok(format!("http://127.0.0.1:{port}")),
            None => Err(Error::NotFound("控制面还没启动过（没有 control.port）".to_owned())),
        }
    }

    /// The address the daemon publishes for people: its LAN address when remote,
    /// loopback otherwise. Used for the status tooltip, never for requests.
    pub fn published_host(&self) -> String {
        host::fs::read_file(&join(&self.app, "control.host"))
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "127.0.0.1".to_owned())
    }
}

pub fn program() -> &'static str {
    if cfg!(windows) { "ij-lsp.exe" } else { "ij-lsp" }
}

/// Joins with a forward slash: every path the host and a shell take on Windows
/// accepts one, and it keeps the two spellings from drifting apart.
pub fn join(base: &str, name: &str) -> String {
    format!("{}/{}", base.trim_end_matches(['/', '\\']), name)
}

/// Rewrites an absolute home path as `~/…`, which is what the host's grants are
/// written against.
fn spell_home(home: &str, path: &str) -> String {
    match path.strip_prefix(home) {
        Some(rest) => format!("~{}", rest.replace('\\', "/")),
        None => path.replace('\\', "/"),
    }
}

fn looks_windows(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() > 2 && bytes[1] == b':' && (bytes[2] == b'\\' || bytes[2] == b'/')
}

/// The user's home directory, looked up once and remembered.
fn home_dir(windows: bool) -> Result<String, Error> {
    if let Ok(Some(saved)) = host::storage::get("home") {
        if !saved.trim().is_empty() {
            return Ok(saved.trim().replace('\\', "/"));
        }
    }
    // `plugin_dir()` is `<home>/.openidea/plugins/<id>/<version>`, so the home
    // is already in hand; asking the OS as well only adds a failure mode.
    if let Ok(dir) = host::fs::plugin_dir() {
        if let Some(index) = dir.find("/.openidea/") {
            let home = &dir[..index];
            if looks_windows(home) || home.starts_with('/') {
                let _ = host::storage::set("home", home);
                return Ok(home.to_owned());
            }
        }
    }
    let (program, args) = if windows {
        ("cmd", vec!["/C".to_owned(), "echo %USERPROFILE%".to_owned()])
    } else {
        // `bash`, not `sh`: the manifest grants one shell per platform and this is
        // the Unix one. Asking for `sh` would need a third grant nobody ticks.
        ("bash", vec!["-c".to_owned(), "printf %s \"$HOME\"".to_owned()])
    };
    let output = host::run_process(program, &args, None)?;
    let home = output.stdout.trim().replace('\\', "/");
    if home.is_empty() {
        return Err(Error::NotFound(format!(
            "找不到用户主目录（{} 没有输出）",
            if windows { "%USERPROFILE%" } else { "$HOME" }
        )));
    }
    let _ = host::storage::set("home", &home);
    Ok(home)
}
