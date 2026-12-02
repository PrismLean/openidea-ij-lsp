//! Everything that has to be true on disk before the IDE can use this proxy:
//! the server unpacked, its EULA accepted, and the language definitions written.
//!
//! `setup` is idempotent and safe to run on every start: it only writes what
//! differs, and it backs up a definition before replacing one it generated
//! earlier.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::langdef;
use crate::paths;
use crate::settings::Settings;

/// Where this installation keeps things.
#[derive(Clone, Debug)]
pub struct Layout {
    pub app: PathBuf,
    pub binary: PathBuf,
    pub settings: PathBuf,
    pub token: PathBuf,
    pub system_path: PathBuf,
    pub server_out: PathBuf,
    pub server_err: PathBuf,
    /// What the running server was started with, so a settings change can be
    /// noticed. A process cannot be asked for its own arguments portably, and
    /// the JVM options never show up in `/proc` on Windows at all.
    pub launch_record: PathBuf,
}

impl Layout {
    pub fn new(app: PathBuf) -> Self {
        Self {
            binary: app.join("bin").join(paths::PROGRAM),
            settings: app.join("settings.json"),
            token: app.join("control.token"),
            system_path: app.join("system"),
            server_out: app.join("server.out"),
            server_err: app.join("server.err"),
            launch_record: app.join("server.launch"),
            app,
        }
    }

    /// The proxy's own path, as the language definition must spell it.
    pub fn proxy(&self) -> String {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.to_str().map(str::to_owned))
            .unwrap_or_else(|| self.binary.to_string_lossy().into_owned())
    }

    pub fn server_root(&self, version: &str) -> PathBuf {
        self.app.join("server").join(version)
    }

    pub fn server(&self, version: &str) -> PathBuf {
        paths::server_binary(&self.app, version)
    }

    /// The bundled server, or a path the settings forced.
    pub fn server_binary(&self, settings: &Settings) -> PathBuf {
        let forced = settings.server_binary.trim();
        if !forced.is_empty() {
            return PathBuf::from(forced);
        }
        self.server(paths::SERVER_VERSION)
    }

    pub fn backup_dir(&self) -> PathBuf {
        self.app.join("backup")
    }

    /// The last few lines this server wrote, for a status report that has to
    /// explain why it is not running. stderr is preferred: the launcher's refusals
    /// (a taken instance directory, an unaccepted EULA) all land there, while
    /// stdout is mostly the JVM banner.
    pub fn log_tail(&self, lines: usize) -> String {
        for path in [&self.server_err, &self.server_out] {
            if let Ok(text) = fs::read_to_string(path) {
                let all: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
                let start = all.len().saturating_sub(lines);
                return all[start..].join("\n");
            }
        }
        String::new()
    }
}

/// Runs a program and returns its combined output.
pub fn run(program: &str, args: &[&str]) -> Result<(i32, String), String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("跑不了 {program}：{e}"))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    Ok((output.status.code().unwrap_or(-1), text))
}

/// A shell to drive the platform's own tools with.
///
/// `bash` on Unix and `cmd` on Windows: both are always present, which matters
/// because the picker that grants a `process:` capability can only pin a
/// program that already exists.
pub fn shell(script: &str) -> Result<(i32, String), String> {
    if cfg!(windows) {
        run("cmd", &["/C", script])
    } else {
        run("bash", &["-c", script])
    }
}

/// Whether something answers on `address` within a short timeout.
pub fn listening(address: &str) -> bool {
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;
    let Ok(addr) = address.parse::<SocketAddr>() else {
        return false;
    };
    TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_ok()
}

/// The pid of the server listening on `port`, found by reading `/proc`.
///
/// `pgrep -f` would match the shell that runs it, because the pattern itself
/// appears in that shell's command line. Windows has no `/proc`; there the
/// answer comes from `tasklist` filtered on the image name.
/// The pid of the server this app directory owns, if it is running.
///
/// Ownership is decided by `--system-path`, not by the port: two app directories
/// can both fall back to the default port, and stopping the other one because it
/// happens to listen on "our" port would take down a server somebody else is
/// using. A foreign server on our port is a conflict to report, never a process
/// to kill.
pub fn server_pid(layout: &Layout, port: u16) -> Option<u32> {
    let system = format!("--system-path={}", layout.system_path.display());
    let marker = format!("--socket=127.0.0.1:{port}");
    if cfg!(windows) {
        // `tasklist` reports neither the port nor the system path, so the command
        // line has to come from somewhere else: PowerShell's CIM query.
        windows_server_pid(&system, &marker)
    } else {
        let entries = fs::read_dir("/proc").ok()?;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|n| n.parse::<u32>().ok()) else {
                continue;
            };
            let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline")) else {
                continue;
            };
            let line = String::from_utf8_lossy(&cmdline).replace('\0', " ");
            if owns(&line, &system, &marker) {
                return Some(pid);
            }
        }
        None
    }
}

/// Windows has no `/proc`, so ask every `intellij-server.exe` for its command
/// line through PowerShell and apply the same two-marker test.
#[cfg(windows)]
fn windows_server_pid(system: &str, marker: &str) -> Option<u32> {
    let script = "$ErrorActionPreference='SilentlyContinue'; Get-CimInstance Win32_Process -Filter \"Name='intellij-server.exe'\" | ForEach-Object { \"$($_.ProcessId)`t$($_.CommandLine)\" }";
    let (code, text) = run("powershell", &["-NoProfile", "-Command", script]).ok()?;
    if code != 0 {
        return None;
    }
    text.lines().find_map(|line| {
        let (pid, command) = line.split_once('\t')?;
        if owns(command, system, marker) {
            pid.trim().parse().ok()
        } else {
            None
        }
    })
}

#[cfg(not(windows))]
fn windows_server_pid(_system: &str, _marker: &str) -> Option<u32> {
    None
}

/// Whether a command line is the server this app directory owns.
///
/// Both markers matter. The program name alone matches every server on the
/// machine; adding the port narrows it to servers that happen to share our port,
/// which on a default port is exactly the case that took down a server belonging
/// to another app directory. `--system-path` is unique per app directory, so it
/// is the one that decides.
fn owns(cmdline: &str, system: &str, marker: &str) -> bool {
    cmdline.contains(paths::SERVER_ENTRY) && cmdline.contains(marker) && cmdline.contains(system)
}

/// Stops the shared server this app directory owns, if it is running.
pub fn stop(layout: &Layout, port: u16) -> Result<Option<u32>, String> {
    let Some(pid) = server_pid(layout, port) else {
        return Ok(None);
    };
    stop_pid(pid, port)?;
    Ok(Some(pid))
}

/// Kills one process and waits until both it and its port are gone.
///
/// The wait covers the address as well as the pid: a caller that starts a new
/// server right after this needs the port free, not just the process gone.
pub fn stop_pid(pid: u32, port: u16) -> Result<(), String> {
    if cfg!(windows) {
        run("taskkill", &["/PID", &pid.to_string(), "/F"])?;
    } else {
        run("kill", &[&pid.to_string()])?;
    }
    let address = format!("127.0.0.1:{port}");
    let gone = || !listening(&address) && !Path::new("/proc").join(pid.to_string()).exists();
    for _ in 0..40 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if gone() {
            return Ok(());
        }
    }
    if !cfg!(windows) {
        run("kill", &["-9", &pid.to_string()])?;
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if gone() {
                return Ok(());
            }
        }
        return Err(format!("{pid} 没停下来，端口 {port} 还在监听"));
    }
    Ok(())
}

/// Path tails that mark a system directory as this product's, in every layout it
/// has shipped.
///
/// 0.1.0 installed under `~/.local/share/openidea-ij-lsp`, so its system path ends
/// `share/openidea-ij-lsp/system`; 0.2.0 installs under `~/.openidea-ij-lsp` to keep
/// a single `fs.read:`/`fs.write:` prefix grant covering it. Only the leaf name is
/// shared between the two, so that is what identifies an install we may take over.
///
/// The leading separator matters: without it `my-openidea-ij-lsp/system` in some
/// unrelated tool's arguments would match too.
const OUR_SYSTEM_TAILS: [&str; 4] = [
    "/.openidea-ij-lsp/system",
    "/openidea-ij-lsp/system",
    "\\.openidea-ij-lsp\\system",
    "\\openidea-ij-lsp\\system",
];

/// Whether a command line points its system directory inside an install of ours.
fn our_install(command: &str) -> bool {
    OUR_SYSTEM_TAILS.iter().any(|tail| command.contains(tail))
}

/// The pid of an `intellij-server` started by an earlier install of this product.
///
/// The signature is the system directory: every install of this plugin names it
/// `<leaf>/system`, so a server whose `--system-path` ends that way is the same
/// product from a different (older) app directory. That is the one case where
/// taking a busy port over is a migration rather than a collision — a server from
/// some other tool on the same port is still a hard error.
pub fn older_install_on(address: &str) -> Option<u32> {
    let port = address.rsplit(':').next()?;
    let marker = format!("--socket=127.0.0.1:{port}");
    if cfg!(windows) {
        return windows_older_install(&marker);
    }
    let entries = fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        let line = String::from_utf8_lossy(&cmdline).replace('\0', " ");
        if line.contains(paths::SERVER_ENTRY) && line.contains(&marker) && our_install(&line) {
            return Some(pid);
        }
    }
    None
}

#[cfg(windows)]
fn windows_older_install(marker: &str) -> Option<u32> {
    let script = "$ErrorActionPreference='SilentlyContinue'; Get-CimInstance Win32_Process -Filter \"Name='intellij-server.exe'\" | ForEach-Object { \"$($_.ProcessId)`t$($_.CommandLine)\" }";
    let (code, text) = run("powershell", &["-NoProfile", "-Command", script]).ok()?;
    if code != 0 {
        return None;
    }
    text.lines().find_map(|line| {
        let (pid, command) = line.split_once('\t')?;
        (command.contains(marker) && our_install(command))
            .then(|| pid.trim().parse().ok())
            .flatten()
    })
}

#[cfg(not(windows))]
fn windows_older_install(_marker: &str) -> Option<u32> {
    None
}

/// Computes the 16-hex-digit EULA hash the server expects.
///
/// The launcher JetBrains ships takes `sha256sum EULA.txt | cut -c1-16`; spelling
/// the whole digest out is rejected.
pub fn eula_hash(server: &Path) -> Result<String, String> {
    // `<root>/bin/intellij-server` → `<root>/EULA.txt`
    let root = server
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| format!("{} 不像一个服务端可执行文件", server.display()))?;
    let path = root.join("EULA.txt");
    let bytes = fs::read(&path).map_err(|e| format!("读不了 {}：{e}", path.display()))?;
    let digest = Sha256::digest(&bytes);
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    Ok(hex[..16].to_owned())
}

/// Downloads and unpacks the bundled server when it is missing.
pub fn ensure_server(layout: &Layout, settings: &Settings, progress: &mut dyn FnMut(&str)) -> Result<PathBuf, String> {
    let server = layout.server_binary(settings);
    let forced = !settings.server_binary.trim().is_empty();
    if server.is_file() {
        return Ok(server);
    }
    if forced {
        return Err(format!("设置里指定的服务端不存在：{}", server.display()));
    }

    let version = paths::SERVER_VERSION;
    let url = paths::archive_url(version);
    let root = layout.server_root(version);
    fs::create_dir_all(&root).map_err(|e| format!("建不了 {}：{e}", root.display()))?;

    progress(&format!("下载 {} …", paths::archive_name(version)));
    let archive = root.join(paths::archive_name(version));
    download(&url, &archive)?;

    if let Some(expected) = paths::archive_sha256(version) {
        let actual = sha256_file(&archive)?;
        if actual != expected {
            let _ = fs::remove_file(&archive);
            return Err(format!("{url} 的校验和不符：期望 {expected}，实际 {actual}"));
        }
    }

    progress("解压 …");
    // The archive holds one directory named after the product
    // (`intellij-server-2027.1`), which is not the build number the app folder is
    // named after, so extracting straight into `root` would leave the binary one
    // level too deep. Unpack beside it and lift the product up instead of guessing
    // the name.
    let staging = root.join(".unpack");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| format!("建不了 {}：{e}", staging.display()))?;
    extract(&archive, &staging)?;
    lift_product(&staging, &root)?;
    let _ = fs::remove_dir_all(&staging);
    let _ = fs::remove_file(&archive);

    if !server.is_file() {
        return Err(format!("解压完却没找到 {}；归档结构可能变了", server.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&server, fs::Permissions::from_mode(0o755));
    }
    Ok(server)
}

/// Moves the product directory out of the unpack staging area into `root`.
///
/// The archive's top level is one directory (`intellij-server-2027.1`), but its
/// name follows the product version, not the build number the app folder uses, so
/// the product is *found* — the directory holding `bin/<server entry>` — rather
/// than named.
fn lift_product(staging: &Path, root: &Path) -> Result<(), String> {
    let product = if staging.join("bin").join(paths::SERVER_ENTRY).is_file() {
        staging.to_path_buf()
    } else {
        let mut found: Option<PathBuf> = None;
        let entries = fs::read_dir(staging).map_err(|e| format!("读不了 {}：{e}", staging.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && path.join("bin").join(paths::SERVER_ENTRY).is_file() {
                found = Some(path);
                break;
            }
        }
        match found {
            Some(path) => path,
            None => {
                return Err(format!(
                    "解压出来的目录里没有 bin/{}，归档结构可能变了",
                    paths::SERVER_ENTRY
                ))
            }
        }
    };
    if product == root {
        return Ok(());
    }
    let entries = fs::read_dir(&product).map_err(|e| format!("读不了 {}：{e}", product.display()))?;
    for entry in entries.flatten() {
        let from = entry.path();
        let Some(name) = from.file_name() else { continue };
        let to = root.join(name);
        let _ = fs::remove_dir_all(&to);
        let _ = fs::remove_file(&to);
        // Same filesystem, so this is a rename; the copy fallback covers a
        // staging directory that ended up on another mount.
        if fs::rename(&from, &to).is_err() {
            copy_tree(&from, &to)?;
        }
    }
    Ok(())
}

/// Copies a file, a directory or a symlink, for the rename fallback.
fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(from).map_err(|e| format!("读不了 {}：{e}", from.display()))?;
    if meta.is_dir() {
        fs::create_dir_all(to).map_err(|e| format!("建不了 {}：{e}", to.display()))?;
        let entries = fs::read_dir(from).map_err(|e| format!("读不了 {}：{e}", from.display()))?;
        for entry in entries.flatten() {
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
    } else if meta.file_type().is_symlink() {
        let target = fs::read_link(from).map_err(|e| format!("读不了链接 {}：{e}", from.display()))?;
        let _ = fs::remove_file(to);
        make_symlink(&target, to)?;
    } else {
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("建不了 {}：{e}", parent.display()))?;
        }
        fs::copy(from, to).map_err(|e| format!("复制 {} 失败：{e}", from.display()))?;
    }
    Ok(())
}

#[cfg(unix)]
fn make_symlink(target: &Path, at: &Path) -> Result<(), String> {
    std::os::unix::fs::symlink(target, at).map_err(|e| format!("建链接 {} 失败：{e}", at.display()))
}

#[cfg(windows)]
fn make_symlink(target: &Path, at: &Path) -> Result<(), String> {
    // The product archive carries no links on Windows; a copy keeps the tree whole
    // when one shows up anyway.
    fs::copy(target, at).map(|_| ()).map_err(|e| format!("建链接 {} 失败：{e}", at.display()))
}

fn download(url: &str, to: &Path) -> Result<(), String> {
    let target = to.to_string_lossy().into_owned();
    // curl first, then wget; on Windows, `curl.exe` ships with the OS since 1803.
    let attempts: Vec<(&str, Vec<String>)> = if cfg!(windows) {
        vec![("curl.exe", vec!["-fL".into(), "--retry".into(), "3".into(), "-o".into(), target.clone(), url.into()])]
    } else {
        vec![
            ("curl", vec!["-fL".into(), "--retry".into(), "3".into(), "-o".into(), target.clone(), url.into()]),
            ("wget", vec!["-q".into(), "-O".into(), target.clone(), url.into()]),
        ]
    };
    let mut last = String::from("机器上既没有 curl 也没有 wget");
    for (program, args) in attempts {
        let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
        match run(program, &borrowed) {
            Ok((0, _)) => return Ok(()),
            Ok((code, text)) => last = format!("{program} 退出码 {code}：{}", text.trim()),
            Err(error) => last = error,
        }
    }
    Err(format!("下载失败：{last}"))
}

fn extract(archive: &Path, into: &Path) -> Result<(), String> {
    let path = archive.to_string_lossy().into_owned();
    let dest = into.to_string_lossy().into_owned();
    let name = archive.to_string_lossy().to_ascii_lowercase();
    if name.ends_with(".zip") {
        // PowerShell is on every supported Windows; `tar` handles zip on modern
        // builds too, and is the fallback when the profile blocks scripts.
        let script = format!(
            "powershell -NoProfile -NonInteractive -Command \"Expand-Archive -LiteralPath '{path}' -DestinationPath '{dest}' -Force\""
        );
        if let Ok((0, _)) = shell(&script) {
            return Ok(());
        }
        let (code, text) = run("tar", &["-xf", &path, "-C", &dest])?;
        if code != 0 {
            return Err(format!("解压 {path} 失败：{}", text.trim()));
        }
        Ok(())
    } else if name.ends_with(".sit") {
        let (code, text) = run("unzip", &["-qo", &path, "-d", &dest])?;
        if code != 0 {
            return Err(format!("解压 {path} 失败：{}", text.trim()));
        }
        Ok(())
    } else {
        let (code, text) = run("tar", &["-xzf", &path, "-C", &dest])?;
        if code != 0 {
            return Err(format!("解压 {path} 失败：{}", text.trim()));
        }
        Ok(())
    }
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("读不了 {}：{e}", path.display()))?;
    let digest = Sha256::digest(&bytes);
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// Writes `java.toml` and `kotlin.toml` everywhere a reader looks, backing up
/// what was there before.
///
/// Returns the languages that ended up installed.
pub fn write_languages(
    layout: &Layout,
    settings: &Settings,
    proxy: &str,
    server: &Path,
    eula: &str,
) -> Result<Vec<String>, String> {
    let backup = layout.backup_dir();
    fs::create_dir_all(&backup).map_err(|e| format!("建不了 {}：{e}", backup.display()))?;

    // Owned here so the entry can borrow them for the whole loop.
    let system_path = layout.system_path.to_string_lossy().into_owned();
    let binary = server.to_string_lossy().into_owned();
    let address = settings.address();
    let options = settings.jvm_options();
    let entry = langdef::ServerEntry {
        proxy,
        binary: &binary,
        system_path: &system_path,
        eula,
        address: &address,
        region: &settings.region,
        data_sharing: &settings.data_sharing,
        idle_timeout: &settings.idle_timeout,
        jvm_options: &options,
    };

    let wanted = settings.languages();
    let dirs = paths::lang_dirs()?;
    let mut written = Vec::new();

    for (index, dir) in dirs.iter().enumerate() {
        fs::create_dir_all(dir).map_err(|e| format!("建不了 {}：{e}", dir.display()))?;
        for language in ["java", "kotlin"] {
            let path = dir.join(format!("{language}.toml"));
            // Backups are keyed by directory so two readers never overwrite each
            // other's copy of the same language.
            let saved = backup.join(format!("{index}-{language}.toml.prev"));
            if !wanted.contains(&language) {
                drop_language(&path, &saved)?;
                continue;
            }
            let text = langdef::render(language, &entry)?;
            // A file the user wrote by hand is left alone: replacing it would
            // throw away whatever they were doing with it.
            if path.is_file() {
                let existing = fs::read_to_string(&path).unwrap_or_default();
                if !existing.starts_with(langdef::MARKER) {
                    continue;
                }
                if existing == text {
                    if index == 0 {
                        written.push(language.to_owned());
                    }
                    continue;
                }
                fs::copy(&path, &saved).map_err(|e| format!("备份 {} 失败：{e}", path.display()))?;
            }
            fs::write(&path, &text).map_err(|e| format!("写不了 {}：{e}", path.display()))?;
            // Reading it back is the only way to know the write really landed.
            let check = fs::read_to_string(&path).map_err(|e| format!("回读 {} 失败：{e}", path.display()))?;
            if check != text {
                return Err(format!("{} 写入后内容不一致", path.display()));
            }
            langdef::verify(language, &check).map_err(|e| format!("{} 校验失败：{e}", path.display()))?;
            if index == 0 {
                written.push(language.to_owned());
            }
        }
    }
    Ok(written)
}

/// Removes a definition this program generated, restoring the backup if one
/// exists. A file the user wrote is never touched.
fn drop_language(path: &Path, saved: &Path) -> Result<(), String> {
    let Ok(existing) = fs::read_to_string(path) else {
        return Ok(());
    };
    if !existing.starts_with(langdef::MARKER) {
        return Ok(());
    }
    if saved.is_file() {
        fs::copy(saved, path).map_err(|e| format!("恢复 {} 失败：{e}", path.display()))?;
    } else {
        fs::remove_file(path).map_err(|e| format!("删除 {} 失败：{e}", path.display()))?;
    }
    Ok(())
}

/// Deletes every index the server keeps, so a settings change that affects
/// imports is actually re-imported.
///
/// The server reuses an index by looking at whether its directory exists, never
/// by checking whether it was built with the current options; without this a
/// changed `kmpImport` keeps using Kotlin-free indexes.
pub fn clear_index() -> Result<usize, String> {
    let mut roots = Vec::new();
    if let Some(cache) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        roots.push(PathBuf::from(cache));
    }
    if let Ok(home) = paths::home() {
        roots.push(home.join(".cache"));
        // The JVM takes `user.home` from the passwd entry, not from `$HOME`, so
        // a server started under another HOME still writes here.
        roots.push(home.join(".cache"));
    }
    let mut removed = 0;
    let mut seen = Vec::new();
    for root in roots {
        let dir = root.join("JetBrains").join("IntelliJServer").join("workspaces");
        if !dir.is_dir() || seen.contains(&dir) {
            continue;
        }
        seen.push(dir.clone());
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if fs::remove_dir_all(entry.path()).is_ok() {
                    removed += 1;
                }
            }
        }
    }
    Ok(removed)
}

/// How long a license command may take before it is killed.
///
/// Without a proxy the JVM's HTTP client sits in a connect timeout and retries;
/// the command then never returns and the button that started it looks dead. Ten
/// minutes is long enough for a slow account round trip and short enough that the
/// UI eventually says something.
pub const LICENSE_TIMEOUT: Duration = Duration::from_secs(300);

/// Runs `intellij-server license …` and returns its output.
///
/// Output goes to a file rather than a pipe: a pipe nobody drains fills up and
/// blocks the child, and a timeout is much easier to enforce when there is
/// nothing to read. The proxy is passed through the JVM's own options because
/// `HTTPS_PROXY` alone reaches nothing inside the JVM.
pub fn license(server: &Path, args: &[&str], proxy: &[String]) -> Result<(i32, String), String> {
    let log = std::env::temp_dir().join(format!("ij-lsp-license-{}.log", std::process::id()));
    let file = fs::File::create(&log).map_err(|e| format!("写不了许可日志 {}：{e}", log.display()))?;
    let mut command = Command::new(server);
    command.arg("license").args(args);
    command.stdin(Stdio::null()).stdout(Stdio::from(file.try_clone().map_err(|e| e.to_string())?));
    command.stderr(Stdio::from(file));
    if !proxy.is_empty() {
        command.env("JAVA_TOOL_OPTIONS", proxy.join(" "));
    }
    let mut child = command.spawn().map_err(|e| format!("跑不了 {}：{e}", server.display()))?;
    let deadline = Instant::now() + LICENSE_TIMEOUT;
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let text = fs::read_to_string(&log).unwrap_or_default();
                return Err(format!(
                    "等了 {} 秒还没有回应。{}许可服务在另一台机器上，若这台机器只能通过代理上网，请在设置里填 proxy。\n{text}",
                    LICENSE_TIMEOUT.as_secs(),
                    ""
                ));
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    let text = fs::read_to_string(&log).unwrap_or_default();
    let _ = fs::remove_file(&log);
    Ok((status.code().unwrap_or(-1), text))
}

/// Runs `intellij-server license login` with this terminal attached.
///
/// The code flow prints a URL and then reads the pasted code from stdin, so the
/// output cannot be captured and shown afterwards: by then the command is already
/// waiting for an answer nobody can type. Inheriting stdio is what makes the
/// terminal the user is looking at the one the question arrives in.
pub fn license_interactive(server: &Path, args: &[&str], proxy: &[String]) -> Result<i32, String> {
    let mut command = Command::new(server);
    command.arg("license").args(args);
    if !proxy.is_empty() {
        command.env("JAVA_TOOL_OPTIONS", proxy.join(" "));
    }
    let status = command.status().map_err(|e| format!("跑不了 {}：{e}", server.display()))?;
    Ok(status.code().unwrap_or(-1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(port: u16, system: &str) -> String {
        format!(
            "/opt/ij/bin/{} --socket=127.0.0.1:{port} --multi-client --system-path={system} --eula=x",
            paths::SERVER_ENTRY
        )
    }

    #[test]
    fn ours_is_claimed() {
        let system = "--system-path=/home/me/.openidea-ij-lsp/system";
        let command = line(64399, "/home/me/.openidea-ij-lsp/system");
        assert!(owns(&command, system, "--socket=127.0.0.1:64399"));
    }

    #[test]
    fn a_foreign_server_on_our_port_is_not_ours() {
        // Same port, a different app directory: this is the case where killing it
        // takes down a server the user is working in.
        let ours = "--system-path=/home/me/.openidea-ij-lsp/system";
        let theirs = line(64399, "/home/someone-else/.openidea-ij-lsp/system");
        assert!(!owns(&theirs, ours, "--socket=127.0.0.1:64399"));
    }

    #[test]
    fn our_server_on_another_port_is_not_ours_either() {
        let system = "--system-path=/home/me/.openidea-ij-lsp/system";
        let command = line(64500, "/home/me/.openidea-ij-lsp/system");
        assert!(!owns(&command, system, "--socket=127.0.0.1:64399"));
    }

    #[test]
    fn both_install_layouts_are_recognised_as_ours() {
        // 0.1.0 put its install under `~/.local/share/openidea-ij-lsp`; 0.2.0 moved
        // to `~/.openidea-ij-lsp`. Missing the first one means an upgrade is
        // refused with "端口被占用" instead of taking the old server over.
        let current = line(64399, "/home/me/.openidea-ij-lsp/system");
        let legacy = line(64399, "/home/me/.local/share/openidea-ij-lsp/system");
        assert!(our_install(&current), "{current}");
        assert!(our_install(&legacy), "{legacy}");
    }

    #[test]
    fn a_stray_match_inside_another_name_is_not_ours() {
        // Without the leading separator `my-openidea-ij-lsp/system` would look like
        // ours, and a busy port held by some other tool would be taken over.
        assert!(!our_install(
            "/opt/other/bin/intellij-server --system-path=/opt/my-openidea-ij-lsp/system"
        ));
    }

    /// The string checks above say what counts as ours; this one checks that the
    /// walk over `/proc` actually reaches that verdict. It failed once in the field
    /// — the 0.1.0 layout went unmatched, so an upgrade was refused as a port
    /// collision instead of taking the old server over.
    #[cfg(unix)]
    #[test]
    fn a_legacy_install_is_found_through_proc() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!("ij-lsp-legacy-{}", std::process::id()));
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        // A shell script stands in for the server: the kernel runs it through
        // /bin/sh and the arguments stay in the command line. It must not `exec`
        // the final sleep — that would replace the whole command line with
        // `sleep 5`, and the matcher would find nothing to match.
        let fake = bin.join(paths::SERVER_ENTRY);
        fs::write(&fake, "#!/bin/sh\nsleep 5\n").unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let system = root.join("share").join("openidea-ij-lsp").join("system");
        fs::create_dir_all(&system).unwrap();

        // Derive the port from the pid so a parallel test cannot collide with it.
        let port = 64900 + (std::process::id() % 90) as u16;
        let mut child = std::process::Command::new(&fake)
            .arg(format!("--socket=127.0.0.1:{port}"))
            .arg("--multi-client")
            .arg(format!("--system-path={}", system.display()))
            .spawn()
            .unwrap();
        let pid = child.id();

        let mut found = None;
        for _ in 0..50 {
            std::thread::sleep(std::time::Duration::from_millis(40));
            found = older_install_on(&format!("127.0.0.1:{port}"));
            if found.is_some() {
                break;
            }
        }

        let _ = child.kill();
        let _ = child.wait();
        let _ = fs::remove_dir_all(&root);
        assert_eq!(found, Some(pid), "旧布局（0.1.0）的服务端应被认领");
    }

    #[test]
    fn the_product_directory_is_lifted_out_of_the_archive() {
        // The archive's top level is `intellij-server-2027.1`, while the app folder
        // is named after the build number, so the two never line up; the directory
        // has to be found by its `bin/`, not by name.
        let root = std::env::temp_dir().join(format!("ij-lsp-lift-{}", std::process::id()));
        let staging = root.join(".unpack");
        let product = staging.join("intellij-server-2027.1");
        fs::create_dir_all(product.join("bin")).unwrap();
        fs::create_dir_all(product.join("lib")).unwrap();
        fs::write(product.join("bin").join(paths::SERVER_ENTRY), b"binary").unwrap();
        fs::write(product.join("lib").join("marker"), b"lib").unwrap();
        fs::create_dir_all(&root).unwrap();

        lift_product(&staging, &root).unwrap();

        assert!(root.join("bin").join(paths::SERVER_ENTRY).is_file());
        assert!(root.join("lib").join("marker").is_file());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_archive_without_a_product_directory_is_reported() {
        let root = std::env::temp_dir().join(format!("ij-lsp-lift-bad-{}", std::process::id()));
        let staging = root.join(".unpack");
        fs::create_dir_all(staging.join("intellij-server-2027.1")).unwrap();
        let error = lift_product(&staging, &root).unwrap_err();
        assert!(error.contains("bin/"), "{error}");
        fs::remove_dir_all(&root).unwrap();
    }
}
