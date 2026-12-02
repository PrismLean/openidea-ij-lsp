//! The operations the CLI and the control plane share.
//!
//! Both entry points must do exactly the same thing for the same request; when
//! they differ, the UI and the terminal start disagreeing about what "setup"
//! means.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::deploy::{self, Layout};
use crate::paths;
use crate::settings::Settings;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerState {
    pub path: String,
    pub present: bool,
    pub version: String,
    pub address: String,
    pub running: bool,
    pub pid: Option<u32>,
    pub eula: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LicenseState {
    pub read: bool,
    pub free_build: bool,
    pub licensed: bool,
    pub source: String,
    pub licensed_to: String,
    pub valid_through: String,
    pub days_left: Option<i64>,
    pub account: String,
    pub message: String,
    /// Whether an activation is worth offering; serialised for the UI.
    pub needs_activation: bool,
    /// The one-line summary; serialised for the UI.
    pub headline: String,
}

impl LicenseState {
    pub fn needs_activation(&self) -> bool {
        self.needs_activation
    }

    /// The state for a licence that could not be read at all.
    pub fn unreadable(message: String) -> Self {
        let mut state = LicenseState { message, ..Default::default() };
        state.refresh();
        state
    }

    /// One line for a status bar or a terminal.
    pub fn headline(&self) -> String {
        self.summarise()
    }

    fn summarise(&self) -> String {
        if !self.read {
            return self.message.clone();
        }
        if self.free_build {
            return "这个构建不需要许可证".to_owned();
        }
        if !self.licensed {
            return "未激活".to_owned();
        }
        let kind = match self.source.as_str() {
            "trial" => "试用",
            "subscription" => "订阅",
            "activationCode" => "激活码",
            "licenseServer" => "许可证服务器",
            "toolbox" => "JetBrains Toolbox",
            "productKeyFile" => "产品密钥文件",
            "eap" => "早期访问计划",
            other => other,
        };
        match self.days_left {
            Some(days) if !self.valid_through.is_empty() => {
                format!("{kind}，有效期至 {}（剩 {days} 天）", self.valid_through)
            }
            Some(days) => format!("{kind}，剩 {days} 天"),
            None => kind.to_owned(),
        }
    }

    /// Parses `intellij-server license status` output.
    pub fn parse(raw: &str) -> Self {
        let mut state = LicenseState { read: true, ..Default::default() };
        for line in raw.lines() {
            let line = line.trim();
            if let Some(value) = line.strip_prefix("License:") {
                let value = value.trim();
                state.licensed = value.starts_with("licensed");
                if value.contains("not licensed") {
                    state.licensed = false;
                }
            } else if let Some(value) = line.strip_prefix("Source:") {
                let value = value.trim();
                state.source = value.split_whitespace().next().unwrap_or_default().to_owned();
                if let Some(rest) = value.split_once("licensed to ") {
                    let rest = rest.1;
                    let (who, tail) = match rest.split_once(", valid through ") {
                        Some((who, tail)) => (who, tail),
                        None => (rest, ""),
                    };
                    state.licensed_to = who.trim().to_owned();
                    if !tail.is_empty() {
                        let through = tail.split(" (").next().unwrap_or_default().trim();
                        state.valid_through = through.to_owned();
                        if let Some(open) = tail.find('(') {
                            if let Some(close) = tail[open..].find(')') {
                                let inner = &tail[open + 1..open + close];
                                state.days_left = inner.split_whitespace().next().and_then(|n| n.parse().ok());
                            }
                        }
                    }
                }
            } else if let Some(value) = line.strip_prefix("Account:") {
                state.account = value.trim().to_owned();
            } else if line.contains("This build does not require a license") {
                state.free_build = true;
                state.licensed = true;
            }
        }
        state.refresh();
        state
    }

    /// Fills in the two fields a client needs but nobody parses: the one line it
    /// prints and whether an activation is worth offering.
    ///
    /// They are stored rather than computed on read because `/status` serialises
    /// this struct, and a method does not appear in the JSON — a UI reading
    /// `headline` off the payload would find nothing and show nothing.
    fn refresh(&mut self) {
        self.needs_activation = self.read && !self.licensed && !self.free_build;
        self.headline = self.summarise();
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanguageState {
    pub name: String,
    pub installed: bool,
    /// `generated`, `foreign`, or `missing`.
    pub kind: String,
    pub path: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub proxy_version: String,
    pub app: String,
    pub proxy: String,
    pub lang_dir: String,
    pub server_home: String,
    pub server: ServerState,
    pub languages: Vec<LanguageState>,
    pub license: LicenseState,
    pub settings: Settings,
    pub jvm_options: Vec<String>,
    /// The proxy in effect and where it came from, as one line for the panel.
    pub proxy_route: String,
    pub disk_free_mb: u64,
    pub notes: Vec<String>,
}

/// Collects everything the UI shows, touching the disk only to read.
pub fn status(layout: &Layout, settings: &Settings) -> Status {
    let server = layout.server_binary(settings);
    let present = server.is_file();
    let eula = if present { deploy::eula_hash(&server).unwrap_or_default() } else { String::new() };
    let pid = deploy::server_pid(layout, settings.port);
    let address = settings.address();

    let lang_dir = paths::lang_dir().unwrap_or_default();
    let mut languages = Vec::new();
    for language in ["java", "kotlin"] {
        let path = lang_dir.join(format!("{language}.toml"));
        let (installed, kind) = match fs::read_to_string(&path) {
            Ok(text) if text.starts_with(crate::langdef::MARKER) => (true, "generated".to_owned()),
            Ok(_) => (false, "foreign".to_owned()),
            Err(_) => (false, "missing".to_owned()),
        };
        languages.push(LanguageState {
            name: language.to_owned(),
            installed,
            kind,
            path: path.to_string_lossy().into_owned(),
        });
    }

    let license = if present {
        match deploy::license(&server, &["status"], &settings.license_options()) {
            Ok((_, raw)) => LicenseState::parse(&raw),
            Err(error) => LicenseState::unreadable(error),
        }
    } else {
        LicenseState::unreadable("服务端还没装".to_owned())
    };

    let mut notes = Vec::new();
    if !present {
        notes.push(format!("{} 不在磁盘上，运行 `ij-lsp setup` 下载", server.display()));
    }
    for language in &languages {
        if language.kind == "foreign" && settings.languages().contains(&language.name.as_str()) {
            notes.push(format!(
                "{} 是你自己的定义，本程序没有覆盖它；要让 IntelliJ 接管请先移走它",
                language.path
            ));
        }
    }
    if pid.is_some() && !deploy::listening(&address) {
        notes.push(format!("进程在但 {address} 没有监听，可能还在启动"));
    }
    // A server that is installed but not running has usually said why on its way
    // out, and that reason is the only thing worth showing next to "not running".
    if present && pid.is_none() {
        let tail = layout.log_tail(5);
        if !tail.is_empty() {
            notes.push(format!("服务端上次的输出：{tail}"));
        }
    }

    Status {
        proxy_version: env!("CARGO_PKG_VERSION").to_owned(),
        app: layout.app.to_string_lossy().into_owned(),
        proxy: layout.proxy(),
        lang_dir: lang_dir.to_string_lossy().into_owned(),
        server_home: paths::server_home().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        server: ServerState {
            path: server.to_string_lossy().into_owned(),
            present,
            version: paths::SERVER_VERSION.to_owned(),
            address,
            running: pid.is_some(),
            pid,
            eula,
        },
        languages,
        license,
        settings: settings.clone(),
        jvm_options: settings.jvm_options(),
        proxy_route: crate::openidea::Proxy::load().describe(),
        disk_free_mb: disk_free_mb(&layout.app),
        notes,
    }
}

fn disk_free_mb(path: &Path) -> u64 {
    #[cfg(unix)]
    {
        let Some(target) = path.to_str() else { return 0 };
        match deploy::run("df", &["-Pm", target]) {
            Ok((0, text)) => text
                .lines()
                .nth(1)
                .and_then(|line| line.split_whitespace().nth(3))
                .and_then(|n| n.parse().ok())
                .unwrap_or(0),
            _ => 0,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        0
    }
}

/// The outcome of `setup`, printed or returned as JSON.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub server: String,
    pub eula: String,
    pub languages: Vec<String>,
    pub pid: Option<u32>,
    pub trial_started: bool,
    pub steps: Vec<String>,
}

/// Makes this machine ready: server unpacked, definitions written, server up.
pub fn setup(
    layout: &Layout,
    settings: &mut Settings,
    mut progress: impl FnMut(&str),
) -> Result<Outcome, String> {
    let mut outcome = Outcome::default();
    for dir in [&layout.app, &layout.system_path] {
        fs::create_dir_all(dir).map_err(|e| format!("建不了 {}：{e}", dir.display()))?;
        progress(&format!("准备 {}", dir.display()));
    }

    let server = deploy::ensure_server(layout, settings, &mut progress)?;
    outcome.server = server.to_string_lossy().into_owned();
    let eula = deploy::eula_hash(&server)?;
    outcome.eula = eula.clone();
    progress(&format!("服务端 {}", server.display()));

    let proxy = layout.proxy();
    // A definition can point at a proxy that is not where this process runs;
    // only an existing path is written, because the IDE fails silently on a
    // command it cannot start.
    if !Path::new(&proxy).is_file() {
        return Err(format!("找不到本程序自己的可执行文件 {proxy}"));
    }

    outcome.languages = deploy::write_languages(layout, settings, &proxy, &server, &eula)?;
    for language in &outcome.languages {
        progress(&format!("语言定义 {}", language));
    }
    settings.save(&layout.settings)?;

    // A settings change may have altered the import options, and the server
    // reuses an index purely by its presence, so a stale import is invisible
    // until something fails to resolve.
    if deploy::server_pid(layout, settings.port).is_some() && !same_server(layout, settings, &server) {
        progress("配置变了，重启服务端");
        deploy::stop(layout, settings.port)?;
    }

    // The process is the authority, not a probe of the port: a server that is
    // shutting down stops accepting slightly before its pid disappears, and the
    // reverse ordering makes `setup` report a pid it never started.
    if deploy::server_pid(layout, settings.port).is_none() {
        if deploy::listening(&settings.address()) {
            // An older install of this same product owns the port: its server was
            // started from another app directory and still indexes fine, but the
            // language definitions are about to point at *this* proxy, so the two
            // would keep separate indexes and separate import options. Taking the
            // port over is the migration; anything else is a genuine conflict and
            // stays an error.
            match deploy::older_install_on(&settings.address()) {
                Some(pid) => {
                    progress(&format!("接管 {}（旧安装的服务端 pid {pid}）", settings.address()));
                    deploy::stop_pid(pid, settings.port)?;
                }
                None => {
                    return Err(format!(
                        "{} 已经被别的进程占着，但它不是本程序启动的服务端；换个端口或先停掉它",
                        settings.address()
                    ))
                }
            }
        }
        progress(&format!("启动服务端，监听 {}", settings.address()));
        start(layout, settings, &server, &eula)?;
    } else {
        progress(&format!("复用已在运行的服务端（pid {:?}）", deploy::server_pid(layout, settings.port)));
    }
    outcome.pid = deploy::server_pid(layout, settings.port);

    if settings.auto_trial {
        let license = deploy::license(&server, &["status"], &settings.license_options())?;
        let state = LicenseState::parse(&license.1);
        if state.needs_activation() {
            progress("开始试用");
            let trial = deploy::license(&server, &["trial"], &settings.license_options())?;
            outcome.trial_started = trial.0 == 0;
        }
    }
    Ok(outcome)
}

/// Whether the running server was started from the binary and options we would
/// use now.
///
/// A process cannot be asked what it was launched with, so the launch writes a
/// record next to it and this compares against that. Without a record — an
/// install from before this existed, or a server someone started by hand — the
/// answer is "no": a restart costs one Gradle import while the index itself
/// survives, whereas a server running on stale import options looks fine and
/// silently keeps failing to resolve symbols.
fn same_server(layout: &Layout, settings: &Settings, server: &Path) -> bool {
    let Ok(record) = fs::read_to_string(&layout.launch_record) else {
        return false;
    };
    let expected = launch_fingerprint(settings, server);
    record.trim() == expected.trim()
}

/// The facts that force a restart: the binary and everything baked into the
/// server's JVM at launch.
fn launch_fingerprint(settings: &Settings, server: &Path) -> String {
    let mut lines = vec![
        format!("binary={}", server.display()),
        format!("address={}", settings.address()),
        format!("region={}", settings.region),
        format!("sharing={}", settings.data_sharing),
        format!("idle={}", settings.idle_timeout),
    ];
    lines.push(format!("jvm={}", settings.jvm_options().join(" ")));
    lines.join("\n")
}

/// Starts the shared server, detached so it outlives the IDE window.
pub fn start(layout: &Layout, settings: &Settings, server: &Path, eula: &str) -> Result<u32, String> {
    let out = fs::File::create(&layout.server_out).map_err(|e| e.to_string())?;
    let err = fs::File::create(&layout.server_err).map_err(|e| e.to_string())?;
    let mut command = std::process::Command::new(server);
    command
        .arg(format!("--socket={}", settings.address()))
        .arg("--multi-client")
        .arg(format!("--system-path={}", layout.system_path.display()))
        .arg(format!("--eula={eula}"))
        .arg(format!("--region={}", settings.region))
        .arg(format!("--data-sharing={}", settings.data_sharing));
    if !settings.idle_timeout.trim().is_empty() {
        command.arg(format!("--idle-timeout={}", settings.idle_timeout));
    }
    // A floating licence is checked out at every start, so the server needs the
    // URL each time; an account or an activation code is already in the store and
    // needs nothing here.
    if !settings.license_server.trim().is_empty() {
        command.arg(format!("--license-server={}", settings.license_server.trim()));
    }
    let options = settings.jvm_options();
    if !options.is_empty() {
        command.env("IJ_JAVA_OPTIONS", options.join(" "));
    }
    command.stdin(std::process::Stdio::null()).stdout(out).stderr(err);

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` only runs in the child, between fork and exec.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }

    let child = command.spawn().map_err(|e| format!("起不了 {}：{e}", server.display()))?;
    let pid = child.id();
    drop(child);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
    while std::time::Instant::now() < deadline {
        if deploy::listening(&settings.address()) {
            // Written only once the server answers, so a failed start never
            // leaves behind a record that claims otherwise.
            let _ = fs::write(&layout.launch_record, launch_fingerprint(settings, server));
            return Ok(pid);
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Err(format!(
        "等了 180 秒 {} 也没有监听；日志在 {}",
        settings.address(),
        layout.server_err.display()
    ))
}

/// Removes the definitions this program wrote and stops the server.
pub fn restore(layout: &Layout, settings: &Settings) -> Result<Vec<String>, String> {
    let mut removed = Vec::new();
    let backup = layout.backup_dir();
    for (index, dir) in paths::lang_dirs()?.iter().enumerate() {
        for language in ["java", "kotlin"] {
            let path = dir.join(format!("{language}.toml"));
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            if !text.starts_with(crate::langdef::MARKER) {
                continue;
            }
            let saved = backup.join(format!("{index}-{language}.toml.prev"));
            if saved.is_file() {
                fs::copy(&saved, &path).map_err(|e| format!("恢复 {} 失败：{e}", path.display()))?;
                removed.push(format!("{language}（已恢复备份）"));
            } else {
                fs::remove_file(&path).map_err(|e| format!("删除 {} 失败：{e}", path.display()))?;
                removed.push(language.to_owned());
            }
        }
    }
    if let Some(pid) = deploy::stop(layout, settings.port)? {
        removed.push(format!("服务端 pid {pid}"));
    }
    Ok(removed)
}

/// Applies a partial JSON patch to the settings and saves them.
pub fn patch_settings(layout: &Layout, current: &Settings, patch: &str) -> Result<Settings, String> {
    let value: serde_json::Value = serde_json::from_str(patch).map_err(|e| format!("设置不是合法 JSON：{e}"))?;
    let object = value.as_object().ok_or("设置必须是一个 JSON 对象")?;
    let mut merged = serde_json::to_value(current).map_err(|e| e.to_string())?;
    let target = merged.as_object_mut().ok_or("内部错误：设置不是对象")?;
    // Serde would ignore a misspelled key, and the UI would report success for
    // a change that never happened; so an unknown name is refused.
    let known: Vec<String> = target.keys().cloned().collect();
    for (key, value) in object {
        if !known.iter().any(|name| name == key) {
            return Err(format!("不认识这个设置项 `{key}`，可用的是：{}", known.join("、")));
        }
        target.insert(key.clone(), value.clone());
    }
    let mut next: Settings = serde_json::from_value(merged).map_err(|e| format!("设置字段不值这个类型：{e}"))?;
    next.normalise();
    next.save(&layout.settings)?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_trial_licence() {
        let raw = "\
License: licensed
Source: trial (Valid), licensed to Trial User, valid through 2026-12-29 (28 days left), id TRIAL-0000-0000
Account: not signed in
Store: /home/user/.config/JetBrains/IntelliJServer/intellij-server.key
";
        let state = LicenseState::parse(raw);
        assert!(state.licensed);
        assert_eq!(state.source, "trial");
        assert_eq!(state.licensed_to, "Trial User");
        assert_eq!(state.valid_through, "2026-12-29");
        assert_eq!(state.days_left, Some(28));
        assert!(!state.needs_activation());
        assert!(state.headline().contains("试用"));
        // The UI reads these off `/status`, so they have to survive serialisation
        // rather than being methods the payload never carries.
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["needsActivation"], serde_json::json!(false));
        assert!(json["headline"].as_str().unwrap().contains("试用"), "{json}");
    }

    #[test]
    fn parses_an_unlicensed_build() {
        let raw = "\
No valid license found
License: not licensed, feature requests are parked (NoLicenseDiscovered)
Account: not signed in
";
        let state = LicenseState::parse(raw);
        assert!(!state.licensed);
        assert!(state.needs_activation());
    }

    #[test]
    fn a_free_build_needs_no_activation() {
        let raw = "\
License: licensed
Source: eap (Valid), licensed to kotlin-server EAP User, valid through 2026-12-24 (23 days left)
This build does not require a license.
";
        let state = LicenseState::parse(raw);
        assert!(state.free_build);
        assert!(state.licensed);
        assert!(!state.needs_activation());
    }
}
