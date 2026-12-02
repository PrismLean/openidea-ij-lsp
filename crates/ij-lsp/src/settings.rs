//! The settings the UI may change, persisted as JSON next to the executable.
//!
//! Everything the proxy can derive from its own location is derived rather than
//! stored: a settings file that disagrees with the directory it sits in is a
//! class of bug worth not having.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// The default port the shared server listens on.
pub const DEFAULT_PORT: u16 = 64399;

fn default_port() -> u16 {
    DEFAULT_PORT
}
/// The default port the control plane listens on.
pub const DEFAULT_CONTROL_PORT: u16 = 64400;

fn default_control_port() -> u16 {
    DEFAULT_CONTROL_PORT
}
fn default_region() -> String {
    "apac".to_owned()
}
fn default_sharing() -> String {
    "none".to_owned()
}
fn default_idle() -> String {
    "30m".to_owned()
}
fn default_heap() -> String {
    "4g".to_owned()
}
fn yes() -> bool {
    true
}

/// Whether this proxy serves an IDE that is not on this machine.
///
/// Two signals, because neither is always there. The plugin sets `IJ_LSP_REMOTE`
/// when it sees its own install path under `remote-plugins` — that is exactly the
/// remote case, and the plugin knows it while the proxy cannot. `SSH_CONNECTION` is
/// the fallback for a proxy started by hand over ssh. The wasm host filters the
/// environment, so the first signal has to exist: relying on the second alone
/// silently failed when the plugin launched the proxy.
fn remote() -> bool {
    if std::env::var_os("IJ_LSP_REMOTE").is_some_and(|value| value != "0") {
        return true;
    }
    std::env::var_os("SSH_CONNECTION").is_some()
}

/// An address on this machine that another machine can reach.
///
/// `SSH_CONNECTION` is `client_ip client_port server_ip server_port`, and that third
/// field is the exact address the remote IDE's SSH session came in on — the one
/// address we know a browser over there can open. Without it, ask the routing table
/// which source address a packet to the outside would use; that fails harmlessly
/// when there is no route, in which case only loopback is left.
fn lan_address() -> Option<String> {
    if let Some(value) = std::env::var_os("SSH_CONNECTION") {
        let text = value.to_string_lossy();
        if let Some(field) = text.split_whitespace().nth(2) {
            if field.parse::<std::net::IpAddr>().is_ok() {
                return Some(field.to_owned());
            }
        }
    }
    let probe = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    probe.connect("1.1.1.1:80").ok()?;
    let address = probe.local_addr().ok()?;
    (!address.ip().is_loopback()).then(|| address.ip().to_string())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// `host:port` the shared server listens on.
    #[serde(default = "default_port")]
    pub port: u16,
    /// `apac`, `americas`, `europe`, …
    #[serde(default = "default_region")]
    pub region: String,
    /// `none`, `anonymous`, `test`, `full`.
    #[serde(default = "default_sharing")]
    pub data_sharing: String,
    /// How long the server idles before exiting; empty keeps the default.
    #[serde(default = "default_idle")]
    pub idle_timeout: String,
    /// `-Xmx` for the server's JVM.
    #[serde(default = "default_heap")]
    pub max_heap: String,
    /// Extra `-D` options, one per entry.
    #[serde(default)]
    pub extra_jvm_options: Vec<String>,
    /// A JDK the server should import Gradle projects with; empty means its own.
    #[serde(default)]
    pub java_home: String,
    /// Import Kotlin Multiplatform source sets. Off by default upstream, which
    /// is why Java cannot see Kotlin code without it.
    #[serde(default = "yes")]
    pub kmp_import: bool,
    /// Resolve Gradle dependencies from the local caches only.
    #[serde(default)]
    pub gradle_offline: bool,
    /// Download library sources so jar symbols can show their source.
    #[serde(default)]
    pub download_sources: bool,
    /// Take the free trial automatically on a fresh install.
    #[serde(default = "yes")]
    pub auto_trial: bool,
    /// Which languages to take over. Both on by default: the point of the
    /// plugin is that Java and Kotlin see each other.
    #[serde(default = "yes")]
    pub java: bool,
    #[serde(default = "yes")]
    pub kotlin: bool,
    /// A server binary to use instead of the bundled one.
    #[serde(default)]
    pub server_binary: String,
    /// Where the control plane listens. Separate from `port`, which carries LSP.
    #[serde(default = "default_control_port")]
    pub control_port: u16,
    /// Address the control plane binds to.
    ///
    /// Empty means "decide": loopback normally, every interface when this machine
    /// is being worked on remotely (`SSH_CONNECTION` is set in the environment the
    /// IDE handed us). A remote window's browser runs on the desktop, so a
    /// loopback URL there points at the desktop's own machine and the panel never
    /// opens.
    #[serde(default)]
    pub control_host: String,
    /// JetBrains License Server (floating licence) URL, when the licence comes
    /// from one.
    ///
    /// The IDE's licence dialog offers three ways to activate: an account, an
    /// activation code, and a licence server URL. The first two are one-shot —
    /// the answer is written into the licence store and never asked again — but
    /// a floating licence is checked out at every start, so the server has to be
    /// told the URL each time (`--license-server`).
    #[serde(default)]
    pub license_server: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            region: default_region(),
            data_sharing: default_sharing(),
            idle_timeout: default_idle(),
            max_heap: default_heap(),
            extra_jvm_options: Vec::new(),
            java_home: String::new(),
            kmp_import: true,
            gradle_offline: false,
            download_sources: false,
            auto_trial: true,
            java: true,
            kotlin: true,
            server_binary: String::new(),
            control_port: DEFAULT_CONTROL_PORT,
            control_host: String::new(),
            license_server: String::new(),
        }
    }
}

impl Settings {
    /// Reads `settings.json`, or the defaults when it is absent or unreadable.
    ///
    /// A corrupt file is deliberately not an error: refusing to start a language
    /// server over a bad settings file would be worse than starting with the
    /// defaults the file was supposed to adjust.
    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let mut settings: Self = serde_json::from_str(&text).unwrap_or_default();
        settings.normalise();
        settings
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("建不了 {}：{e}", parent.display()))?;
        }
        let mut text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        text.push('\n');
        std::fs::write(path, text).map_err(|e| format!("写不了 {}：{e}", path.display()))
    }

    /// Keeps a hand-edited file from producing a server that cannot start.
    pub fn normalise(&mut self) {
        if self.port < 1024 {
            self.port = DEFAULT_PORT;
        }
        if self.control_port < 1024 {
            self.control_port = DEFAULT_CONTROL_PORT;
        }
        // The two cannot share a port; the server keeps the one it already had.
        if self.control_port == self.port {
            self.control_port = DEFAULT_CONTROL_PORT;
            if self.control_port == self.port {
                self.control_port = self.port + 1;
            }
        }
        if !self.region.is_empty() && !REGIONS.contains(&self.region.as_str()) {
            self.region = default_region();
        }
        if self.region.is_empty() {
            self.region = default_region();
        }
        if !SHARING.contains(&self.data_sharing.as_str()) {
            self.data_sharing = default_sharing();
        }
        if self.max_heap.trim().is_empty() {
            self.max_heap = default_heap();
        }
    }

    pub fn address(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    /// Address the control plane binds to.
    ///
    /// An explicit `controlHost` wins. Otherwise loopback, unless this process was
    /// started by an IDE reached over SSH — then the browser showing the panel runs
    /// on the other machine, where `127.0.0.1` is not us, and the only address that
    /// can work is this host's own. The panel still requires the token, which lives
    /// in a 0600 file here.
    pub fn control_bind(&self) -> String {
        let host = self.control_host.trim();
        if !host.is_empty() {
            return format!("{host}:{}", self.control_port);
        }
        if remote() {
            return format!("0.0.0.0:{}", self.control_port);
        }
        format!("127.0.0.1:{}", self.control_port)
    }

    /// The address a client on the IDE's machine should open.
    ///
    /// Differs from [`Settings::control_bind`] only when binding every interface: a
    /// wildcard is not openable, so the LAN address is named instead.
    pub fn control_url_host(&self) -> String {
        let host = self.control_host.trim();
        if !host.is_empty() && host != "0.0.0.0" {
            return host.to_owned();
        }
        if remote() || host == "0.0.0.0" {
            if let Some(address) = lan_address() {
                return address;
            }
        }
        "127.0.0.1".to_owned()
    }

    /// The JVM options the server is started with, in order.
    pub fn jvm_options(&self) -> Vec<String> {
        self.jvm_options_with(&crate::openidea::Proxy::load())
    }

    /// [`Self::jvm_options`] against a given proxy configuration.
    ///
    /// Split out so a test can state what the IDE is configured to do instead of
    /// reading whatever this machine happens to have.
    pub fn jvm_options_with(&self, proxy: &crate::openidea::Proxy) -> Vec<String> {
        let mut options = vec![format!("-Xmx{}", self.max_heap.trim())];
        if self.kmp_import {
            options.push("-Dcom.jetbrains.ls.imports.gradle.kmp.import=true".to_owned());
        }
        if self.gradle_offline {
            options.push("-Dcom.jetbrains.ls.imports.gradle.offline=true".to_owned());
        }
        if self.download_sources {
            options.push("-Dcom.jetbrains.ls.imports.gradle.download.sources=true".to_owned());
        }
        let java_home = self.java_home.trim();
        if !java_home.is_empty() {
            options.push(format!("-Dcom.jetbrains.ls.imports.gradle.java.home={java_home}"));
        }
        // Resolving dependencies is the server's own HTTP client, and the IDE's
        // proxy applies to it just as it applies to the IDE's. Before the user's
        // own options, so an explicit `-Dhttp.proxyHost` of theirs still wins.
        options.extend(proxy.jvm_args());
        options.extend(self.extra_jvm_options.iter().map(|o| o.trim().to_owned()).filter(|o| !o.is_empty()));
        options
    }

    /// [`Self::jvm_options`] for the licence commands: the same proxy, plus short
    /// connection timeouts.
    pub fn license_options(&self) -> Vec<String> {
        let mut options = crate::openidea::Proxy::load().jvm_args();
        options.push("-Dsun.net.client.defaultConnectTimeout=8000".to_owned());
        options.push("-Dsun.net.client.defaultReadTimeout=20000".to_owned());
        options
    }

    /// The languages this install takes over.
    pub fn languages(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.java {
            out.push("java");
        }
        if self.kotlin {
            out.push("kotlin");
        }
        out
    }
}

pub const REGIONS: [&str; 7] = ["africa", "americas", "apac", "china", "europe", "middle_east", "oceania"];
pub const SHARING: [&str; 4] = ["none", "anonymous", "test", "full"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_an_empty_file_into_defaults() {
        let dir = std::env::temp_dir().join(format!("ij-lsp-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, "{}").unwrap();
        let settings = Settings::load(&path);
        assert_eq!(settings.port, DEFAULT_PORT);
        assert!(settings.kmp_import);
        assert_eq!(settings.languages(), ["java", "kotlin"]);
    }

    #[test]
    fn a_broken_file_falls_back_to_defaults_instead_of_failing() {
        let dir = std::env::temp_dir().join(format!("ij-lsp-broken-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(Settings::load(&path).port, DEFAULT_PORT);
    }

    #[test]
    fn jvm_options_follow_the_toggles() {
        let mut settings = Settings::default();
        settings.max_heap = "6g".to_owned();
        settings.kmp_import = false;
        settings.gradle_offline = true;
        assert_eq!(
            settings.jvm_options_with(&crate::openidea::Proxy { mode: crate::openidea::Mode::None, ..Default::default() }),
            ["-Xmx6g", "-Dcom.jetbrains.ls.imports.gradle.offline=true"]
        );
    }

    #[test]
    fn a_following_proxy_reaches_the_server_as_options() {
        let settings = Settings::default();
        let proxy = crate::openidea::Proxy {
            mode: crate::openidea::Mode::Manual,
            host: "192.0.2.10".into(),
            port: 7890,
            ..Default::default()
        };
        let options = settings.jvm_options_with(&proxy);
        assert!(options.contains(&"-Dhttp.proxyHost=192.0.2.10".to_owned()));
        assert!(options.contains(&"-Dhttps.proxyPort=7890".to_owned()));
    }

    #[test]
    fn a_silly_port_is_replaced() {
        let mut settings = Settings::default();
        settings.port = 80;
        settings.normalise();
        assert_eq!(settings.port, DEFAULT_PORT);
    }

    #[test]
    fn the_proxy_comes_from_the_ides_settings_not_the_environment() {
        // No environment variable can change this: the file is the only source.
        let proxy = crate::openidea::Proxy::parse("[proxy]\nmode = \"none\"\n").unwrap();
        assert!(proxy.jvm_args().is_empty());
    }
}
