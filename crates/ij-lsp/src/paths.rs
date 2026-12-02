//! Where everything lives.
//!
//! The layout is derived from the location of this executable, so the plugin
//! and the proxy agree without exchanging a configuration file:
//!
//! ```text
//! <app>/                       ~/.openidea-ij-lsp
//!   bin/ij-lsp[.exe]           this program
//!   settings.json              what the UI may change
//!   control.token              the control plane's bearer token
//!   system/                    the server's --system-path
//!   server/out.log err.log     the server's streams
//!   server/<version>/          an unpacked intellij-server
//! ```

use std::path::{Path, PathBuf};

/// The name of this program, which also names its directory.
pub const PROGRAM: &str = if cfg!(windows) { "ij-lsp.exe" } else { "ij-lsp" };

/// The server's executable inside an unpacked archive.
pub const SERVER_ENTRY: &str = if cfg!(windows) { "intellij-server.exe" } else { "intellij-server" };

/// The build this proxy is written against.
pub const SERVER_VERSION: &str = "271.3588.0";

/// The user's home directory, without pulling in a crate for it.
pub fn home() -> Result<PathBuf, String> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    match std::env::var_os(key) {
        Some(value) if !value.is_empty() => Ok(PathBuf::from(value)),
        _ => Err(format!("环境变量 {key} 没有设置，无法确定主目录")),
    }
}

/// The directory the plugin installs this program into, spelled relative to the
/// home directory. `plugin.toml` grants `fs.read:`/`fs.write:` for exactly
/// `~/` + this name, so the two literals must stay in step.
pub const APP_LEAF: &str = ".openidea-ij-lsp";

/// `~/.openidea-ij-lsp`.
///
/// Kept directly under the home directory on every platform on purpose: the plugin
/// carries an `fs.read:`/`fs.write:` grant for exactly this path, and a grant is a
/// literal prefix match. `%LOCALAPPDATA%` on Windows is not under the home directory,
/// so writing there would need a second, per-user grant that a manifest cannot spell.
pub fn default_app() -> Result<PathBuf, String> {
    Ok(home()?.join(APP_LEAF))
}

/// The app directory this executable belongs to.
///
/// `--app-dir` wins; otherwise the parent of the `bin` directory holding the
/// running executable. A layout that doesn't look like `<app>/bin/<program>`
/// falls back to the default location rather than inventing a directory next to
/// whatever the caller happened to type.
pub fn app_dir(override_dir: Option<&str>) -> Result<PathBuf, String> {
    if let Some(dir) = override_dir.filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    match std::env::current_exe() {
        Ok(exe) => {
            let bin = exe.parent();
            let app = bin.and_then(Path::parent);
            match (bin, app) {
                (Some(bin), Some(app)) if bin.file_name().is_some_and(|n| n == "bin") => Ok(app.to_path_buf()),
                _ => default_app(),
            }
        }
        Err(_) => default_app(),
    }
}

/// The directory OpenIDEA reads language definitions from.
///
/// This is the *server* side of the connection: when the desktop runs on
/// Windows and the project on Linux, only `openidea-server` on the Linux box
/// reads this, so the path must be resolved there.
pub fn server_home() -> Result<PathBuf, String> {
    match std::env::var_os("OPENIDEA_SERVER_HOME").filter(|v| !v.is_empty()) {
        Some(value) => Ok(PathBuf::from(value)),
        None => Ok(home()?.join(".openidea")),
    }
}

/// Where language definitions go.
pub fn lang_dir() -> Result<PathBuf, String> {
    Ok(server_home()?.join("config").join("languages"))
}

/// The desktop application's own configuration directory.
///
/// A local project has no separate server process: the application that runs
/// the project reads definitions from here. `dirs::config_dir()` is `%APPDATA%`
/// on Windows and `$XDG_CONFIG_HOME` (or `~/.config`) elsewhere, and the
/// product's folder under it is fixed.
fn desktop_config() -> Result<PathBuf, String> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .ok_or("找不到 APPDATA")?
    } else {
        match std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
            Some(value) => PathBuf::from(value),
            None => home()?.join(".config"),
        }
    };
    Ok(base.join("ai.l0ng.openidea"))
}

/// Every directory a definition may have to be written to.
///
/// There are two readers. A remote project is served by `openidea-server`, which
/// reads `<server-home>/config/languages`. A local project is served by the
/// desktop application, which reads its own config directory. The server one is
/// always written; the desktop one only when that application is installed
/// there, so nothing invents directories on a machine that has no desktop.
pub fn lang_dirs() -> Result<Vec<PathBuf>, String> {
    let mut dirs = vec![lang_dir()?];
    if let Ok(desktop) = desktop_config() {
        if desktop.is_dir() {
            dirs.push(desktop.join("languages"));
        }
    }
    Ok(dirs)
}

/// The bundled server for a version, if it was unpacked.
pub fn server_binary(app: &Path, version: &str) -> PathBuf {
    app.join("server").join(version).join("bin").join(SERVER_ENTRY)
}

/// The archive name JetBrains publishes for this platform and build.
///
/// Four shapes exist; the platform suffix is not the same on every OS, and the
/// Windows one uses a dot where the others use a hyphen.
pub fn archive_name(version: &str) -> String {
    if cfg!(windows) {
        if cfg!(target_arch = "aarch64") {
            format!("intellij-server-{version}-aarch64.win.zip")
        } else {
            format!("intellij-server-{version}.win.zip")
        }
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            format!("intellij-server-{version}-aarch64.sit")
        } else {
            format!("intellij-server-{version}.sit")
        }
    } else if cfg!(target_arch = "aarch64") {
        format!("intellij-server-{version}-aarch64.tar.gz")
    } else {
        format!("intellij-server-{version}.tar.gz")
    }
}

/// The published checksum for a build on this platform, when one is known.
pub fn archive_sha256(version: &str) -> Option<&'static str> {
    match (version, cfg!(windows)) {
        ("271.3588.0", true) => Some("3d5f67d2ff3db0a3a66a52ea20d1f0c4e9a4b3b6bcd9ff34e55ceb21f4694478"),
        ("271.3588.0", false) if cfg!(target_os = "linux") && cfg!(target_arch = "x86_64") => {
            Some("91bd59215a96988ba24941735ef39a7dae66f6f5d097d1d1abecf4aaced5734c")
        }
        _ => None,
    }
}

/// The URL an archive is published at.
pub fn archive_url(version: &str) -> String {
    let root = std::env::var("IJ_LSP_DOWNLOAD_ROOT")
        .unwrap_or_else(|_| "https://download.jetbrains.com/language-server/intellij-server".to_owned());
    format!("{root}/{version}/{}", archive_name(version))
}

/// Whether a path is absolute on the platform that wrote it.
///
/// Both forms are accepted because a definition can be written on one host and
/// read on another: the desktop generates it, the server that reads it may be a
/// Windows machine, and `langdef` has to judge the string it was handed rather
/// than the platform it happens to run on.
pub fn is_absolute(path: &str) -> bool {
    path.starts_with('/') || (path.as_bytes().get(1) == Some(&b':') && path.as_bytes().get(2) == Some(&b'/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_install_directory_sits_under_the_home_directory() {
        // The plugin's fs grants are spelled `~/.openidea-ij-lsp`, and the host
        // compares them as text prefixes against this path. If the leaf moved, the
        // plugin would look authorised and still fail to write.
        let app = default_app().expect("home");
        assert_eq!(app.file_name().and_then(|n| n.to_str()), Some(APP_LEAF));
        let home = home().expect("home");
        assert!(app.starts_with(&home), "{app:?} is not under {home:?}");
    }

    #[test]
    fn absoluteness_is_judged_by_shape_not_by_the_host_that_asks() {
        assert!(is_absolute("C:/Users/x/bin/ij-lsp.exe"));
        assert!(is_absolute("/home/x/bin/ij-lsp"));
        assert!(!is_absolute("bin/ij-lsp"));
        assert!(!is_absolute(""));
    }
}
