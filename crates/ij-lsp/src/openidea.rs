//! What OpenIDEA itself would do about the network, read from the IDE's own
//! settings instead of guessed from this process's environment.
//!
//! The IDE has one proxy configuration (Appearance & Behavior › System Settings ›
//! HTTP Proxy) and applies it to everything it starts: it exports `HTTP_PROXY` to
//! child processes and, for the JVMs it launches, appends the same configuration
//! as `-D` options (`crates/ide-core/src/proxy_settings.rs`, `jvm_args`). This
//! program is a child of the IDE — started by the plugin through a shell, or by
//! the language-server launcher — and it starts a JVM of its own. Inheriting the
//! variables is not enough: a JVM reads none of them, and the host filters the
//! environment it hands to the processes the plugin starts.
//!
//! So the configuration is read from the file the IDE writes it to and turned
//! into the same `-D` options the IDE would have produced. Three modes, as the
//! IDE spells them: `none` (direct), `auto` (whatever the system says) and
//! `manual` (this host and port, HTTP or SOCKS, with a "no proxy for" list).

use std::path::Path;

use crate::paths;

/// `Appearance & Behavior › System Settings › HTTP Proxy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proxy {
    pub mode: Mode,
    pub kind: Kind,
    pub host: String,
    pub port: u16,
    /// Hosts reached directly, comma-separated; `*` matches any run of characters.
    pub no_proxy: String,
    pub authenticate: bool,
    pub login: String,
    pub password: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Every connection goes direct.
    None,
    /// The system's proxy: `HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY` of the environment.
    Auto,
    /// The proxy configured in the IDE.
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Http,
    /// Host names resolve on the proxy (`socks5h`).
    Socks,
}

/// Loopback never goes through the manual proxy; the IDE hard-codes the same list.
const LOOPBACK: [&str; 2] = ["localhost", "127.0.0.1"];

impl Default for Proxy {
    fn default() -> Self {
        Self {
            // The IDE's own default: defer to the system.
            mode: Mode::Auto,
            kind: Kind::Http,
            host: String::new(),
            port: 80,
            no_proxy: String::new(),
            authenticate: false,
            login: String::new(),
            password: String::new(),
        }
    }
}

impl Proxy {
    /// A manual proxy with a host: the only case that produces options to pass on.
    pub fn manual(&self) -> bool {
        self.mode == Mode::Manual && !self.host.trim().is_empty()
    }

    /// The configuration the IDE currently has, or its default when nothing is
    /// written yet. A broken file is reported to the log and treated as `auto`
    /// rather than silently becoming "no proxy at all": going direct when a
    /// proxy is configured is exactly the failure this module exists to avoid.
    pub fn load() -> Self {
        let Ok(home) = paths::server_home() else {
            return Self::default();
        };
        let path = home.join("config").join("settings.toml");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            // No settings file yet: the IDE has never been asked, so it is on its default.
            Err(_) => return Self::default(),
        };
        let mut proxy = Self::parse(&text).unwrap_or_else(|error| {
            eprintln!("ij-lsp: 看不懂 {} 里的代理配置（{error}），按系统代理想", path.display());
            Self::default()
        });
        proxy.password = read_password(&home);
        proxy
    }

    /// The `[proxy]` table of an OpenIDEA `settings.toml`.
    pub fn parse(text: &str) -> Result<Self, String> {
        // An empty file is a file with no settings, not a broken one; the TOML
        // parser is less forgiving than that.
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        // `toml::Value`'s `FromStr` parses a single value, not a document; `Table`
        // is the one that reads a file.
        let document: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
        let Some(table) = document.get("proxy").and_then(toml::Value::as_table) else {
            return Ok(Self::default());
        };
        let string = |key: &str| table.get(key).and_then(toml::Value::as_str).unwrap_or_default().to_owned();
        let flag = |key: &str| table.get(key).and_then(toml::Value::as_bool).unwrap_or(false);
        let mode = match string("mode").as_str() {
            "manual" => Mode::Manual,
            "none" => Mode::None,
            // Absent or `auto`, and anything this build does not know: defer to the
            // system rather than invent a route the user did not ask for.
            _ => Mode::Auto,
        };
        let kind = match string("kind").as_str() {
            "socks" => Kind::Socks,
            _ => Kind::Http,
        };
        let port = table
            .get("port")
            .and_then(toml::Value::as_integer)
            .filter(|port| (1..=65535).contains(port))
            .map(|port| port as u16)
            .unwrap_or_else(|| if kind == Kind::Socks { 1080 } else { 80 });
        Ok(Self {
            mode,
            kind,
            host: string("host"),
            port,
            no_proxy: string("noProxy"),
            authenticate: flag("authenticate"),
            login: string("login"),
            password: String::new(),
        })
    }

    /// The password, which the IDE keeps out of `settings.toml`.
    ///
    /// On a headless host there is no credential store, so the IDE can only keep
    /// it for the session — after a restart the file is gone and a proxy that
    /// wants a password cannot be used by anything we start. Saying that is more
    /// useful than a connection that hangs with no explanation.
    pub fn password_missing(&self) -> bool {
        self.manual() && self.authenticate && self.login.trim().is_empty()
    }

    /// The `-D` options that make a JVM follow this configuration, in the same
    /// shape the IDE gives its own JVMs.
    pub fn jvm_args(&self) -> Vec<String> {
        match self.mode {
            // Only the JVMs that read the system proxy (macOS, Windows) act on this.
            Mode::Auto => vec!["-Djava.net.useSystemProxies=true".to_owned()],
            Mode::None => Vec::new(),
            Mode::Manual if !self.manual() => Vec::new(),
            Mode::Manual => match self.kind {
                Kind::Http => {
                    let host = self.host.trim();
                    let port = self.port;
                    let mut args = vec![
                        format!("-Dhttp.proxyHost={host}"),
                        format!("-Dhttp.proxyPort={port}"),
                        format!("-Dhttps.proxyHost={host}"),
                        format!("-Dhttps.proxyPort={port}"),
                    ];
                    let hosts = self.non_proxy_hosts();
                    if !hosts.is_empty() {
                        args.push(format!("-Dhttp.nonProxyHosts={}", hosts.join("|")));
                    }
                    if self.authenticate && !self.login.trim().is_empty() {
                        // Read by `java.net.HttpURLConnection` and by the JDK's HTTP
                        // client through the default authenticator.
                        args.push(format!("-Dhttp.proxyUser={}", self.login.trim()));
                        args.push(format!("-Dhttps.proxyUser={}", self.login.trim()));
                        if !self.password.is_empty() {
                            args.push(format!("-Dhttp.proxyPassword={}", self.password));
                            args.push(format!("-Dhttps.proxyPassword={}", self.password));
                        }
                    }
                    args
                }
                // SOCKS proxies every TCP connection, so there is one property pair.
                Kind::Socks => vec![
                    format!("-DsocksProxyHost={}", self.host.trim()),
                    format!("-DsocksProxyPort={}", self.port),
                    "-Djava.net.useSystemProxies=false".to_owned(),
                ],
            },
        }
    }

    /// `no_proxy` entries in the JVM's `http.nonProxyHosts` format.
    ///
    /// CIDR ranges and IPv6 literals have no equivalent there and are dropped —
    /// the IDE drops them for its own JVMs for the same reason.
    fn non_proxy_hosts(&self) -> Vec<String> {
        let mut hosts: Vec<String> = LOOPBACK.iter().map(|host| (*host).to_owned()).collect();
        for entry in self.no_proxy.split([',', ';', '\n']).map(str::trim).filter(|entry| !entry.is_empty()) {
            let entry = entry.to_ascii_lowercase();
            if entry.contains(['/', ':', '[', ']']) || hosts.contains(&entry) {
                continue;
            }
            hosts.push(entry);
        }
        hosts
    }

    /// One line for the panel: which proxy is in effect and where it came from.
    pub fn describe(&self) -> String {
        match self.mode {
            Mode::None => "直连（IDE 设置里选了不代理）".to_owned(),
            Mode::Auto => "跟随系统代理（IDE 设置里是自动）".to_owned(),
            Mode::Manual if !self.manual() => "直连（IDE 设置里选了手动但没填主机）".to_owned(),
            Mode::Manual => {
                let scheme = match self.kind {
                    Kind::Http => "http",
                    Kind::Socks => "socks5h",
                };
                let mut line = format!("{scheme}://{}:{}（来自 IDE 设置）", self.host.trim(), self.port);
                if self.authenticate && self.login.trim().is_empty() {
                    line.push_str("，但密码没取到：这台机器的凭据存储里没有，重启后会丢，请在 IDE 里重填");
                }
                line
            }
        }
    }
}

/// The password the IDE kept beside its settings, if it kept one at all.
fn read_password(home: &Path) -> String {
    let path = home.join("data").join("proxy-password.json");
    let Ok(text) = std::fs::read_to_string(path) else {
        return String::new();
    };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| value.get("httpProxy").and_then(|v| v.as_str()).map(str::to_owned))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manual(host: &str, port: u16) -> Proxy {
        Proxy { mode: Mode::Manual, host: host.into(), port, ..Proxy::default() }
    }

    #[test]
    fn the_ides_own_default_is_auto() {
        assert_eq!(Proxy::parse("").unwrap(), Proxy::default());
        assert_eq!(Proxy::parse("[editor]\nfont-size = 13\n").unwrap(), Proxy::default());
        assert_eq!(Proxy::default().mode, Mode::Auto);
        assert_eq!(Proxy::default().jvm_args(), ["-Djava.net.useSystemProxies=true"]);
    }

    #[test]
    fn a_manual_proxy_becomes_the_same_options_the_ide_would_pass() {
        let text = r#"
[proxy]
host = "192.0.2.10"
mode = "manual"
port = 7890
"#;
        let proxy = Proxy::parse(text).unwrap();
        assert!(proxy.manual());
        assert_eq!(
            proxy.jvm_args(),
            [
                "-Dhttp.proxyHost=192.0.2.10",
                "-Dhttp.proxyPort=7890",
                "-Dhttps.proxyHost=192.0.2.10",
                "-Dhttps.proxyPort=7890",
                "-Dhttp.nonProxyHosts=localhost|127.0.0.1",
            ]
        );
    }

    #[test]
    fn no_proxy_entries_keep_host_globs_and_drop_cidr_and_ipv6() {
        let proxy = Proxy {
            no_proxy: "*.corp.com, 172.0.0.0/8, [::1], ::1, localhost".into(),
            ..manual("proxy.corp", 3128)
        };
        assert_eq!(proxy.jvm_args().last().unwrap(), "-Dhttp.nonProxyHosts=localhost|127.0.0.1|*.corp.com");
    }

    #[test]
    fn a_socks_proxy_uses_the_socks_properties() {
        let proxy = Proxy { kind: Kind::Socks, ..manual("10.0.0.1", 1080) };
        assert_eq!(
            proxy.jvm_args(),
            ["-DsocksProxyHost=10.0.0.1", "-DsocksProxyPort=1080", "-Djava.net.useSystemProxies=false"]
        );
    }

    #[test]
    fn the_other_two_modes_go_direct() {
        assert!(Proxy { mode: Mode::None, ..manual("proxy", 3128) }.jvm_args().is_empty());
        // Manual without a host is direct, and says so rather than looking configured.
        let empty = manual(" ", 80);
        assert!(empty.jvm_args().is_empty());
        assert!(empty.describe().contains("没填主机"));
    }

    #[test]
    fn credentials_reach_the_options_and_a_lost_password_is_named() {
        let proxy = Proxy { authenticate: true, login: "me".into(), password: "pw".into(), ..manual("proxy", 3128) };
        let args = proxy.jvm_args();
        assert!(args.contains(&"-Dhttp.proxyUser=me".to_owned()));
        assert!(args.contains(&"-Dhttps.proxyPassword=pw".to_owned()));
        // Without a login there is nothing to authenticate with, and the machine
        // has no credential store to ask: the panel has to say that out loud.
        let lost = Proxy { authenticate: true, ..manual("proxy", 3128) };
        assert!(lost.password_missing());
        assert!(lost.describe().contains("密码没取到"));
    }

    #[test]
    fn a_broken_file_is_an_error_not_a_silent_direct_route() {
        assert!(Proxy::parse("[proxy\nhost = ").is_err());
    }
}
