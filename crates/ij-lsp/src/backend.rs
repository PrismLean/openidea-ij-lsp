//! Finds — or starts — the one shared `intellij-server` this proxy talks to.
//!
//! The server is started detached on purpose. It owns one index for every
//! window, so its lifetime must not be tied to the client session that happened
//! to need it first: closing a window must not tear down the index the other
//! window is still using. On Unix `setsid`, on Windows a new process group with
//! no inherited console, is what makes that true.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const PROBE_TIMEOUT: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(200);

pub struct Backend {
    /// `host:port` on the loopback interface.
    pub address: String,
    /// The server executable, needed only if nothing answers yet.
    pub binary: Option<String>,
    pub system_path: Option<String>,
    pub eula: Option<String>,
    pub region: String,
    pub data_sharing: String,
    pub idle_timeout: Option<String>,
    pub jvm_options: Vec<String>,
    pub debug: bool,
}

fn log(on: bool, message: &str) {
    if on {
        eprintln!("[ij-lsp] {message}");
    }
}

/// Opens the lock file, blocking until this process is the only one holding it.
///
/// Unix locks after opening (`flock`); Windows has no `flock`, so the exclusive
/// share mode of the open itself is the lock, which means the open can fail
/// with a sharing violation and has to be retried.
fn open_lock(path: &str) -> Result<File, String> {
    #[cfg(unix)]
    {
        OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)
            .map_err(|e| format!("打不开锁文件 {path}：{e}"))
    }
    #[cfg(not(unix))]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            match OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                // No sharing: another process opening the same file fails with
                // a sharing violation until this handle is dropped.
                .share_mode(0)
                .open(path)
            {
                Ok(file) => return Ok(file),
                Err(e) if Instant::now() >= deadline => {
                    return Err(format!("锁定 {path} 超时：{e}"));
                }
                Err(_) => thread::sleep(Duration::from_millis(150)),
            }
        }
    }
}

impl Backend {
    fn sock_addr(&self) -> Result<SocketAddr, String> {
        self.address
            .parse()
            .map_err(|_| format!("后端地址不是 host:port：`{}`", self.address))
    }

    /// One short attempt; `Err` just means "nothing is listening".
    fn probe(&self) -> io::Result<TcpStream> {
        let addr = self.sock_addr().map_err(io::Error::other)?;
        let stream = TcpStream::connect_timeout(&addr, PROBE_TIMEOUT)?;
        stream.set_nodelay(true)?;
        Ok(stream)
    }

    fn lock_path(&self) -> String {
        match &self.system_path {
            Some(path) => format!("{path}.lock"),
            None => std::env::temp_dir()
                .join("ij-lsp.lock")
                .to_string_lossy()
                .into_owned(),
        }
    }

    /// Held only while deciding whether to start the server. Two windows that
    /// cold-start at the same moment would otherwise both spawn one.
    ///
    /// A blocking lock, not a polling one: a second window should wait for the
    /// first to finish deciding rather than racing it.
    fn acquire_lock(&self) -> Result<File, String> {
        let path = self.lock_path();
        if let Some(parent) = Path::new(&path).parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file = open_lock(&path)?;
        // SAFETY: `flock` only takes an fd we own and stays valid while `file`
        // lives.
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
            if rc != 0 {
                return Err(format!("锁定 {path} 失败：{}", io::Error::last_os_error()));
            }
        }
        #[cfg(not(unix))]
        {
            // Windows has no `flock`; the exclusive open above already is the
            // lock, so there is nothing left to wait for.
            let _ = &file;
        }
        Ok(file)
    }

    fn spawn(&self) -> Result<(), String> {
        let binary = self
            .binary
            .as_deref()
            .ok_or("共享服务端没有在运行，而这一份定义里也没有给出 intellij-server 的路径")?;
        let system_path = self
            .system_path
            .as_deref()
            .ok_or("共享服务端没有在运行，也没有给出 --system-path")?;
        let eula = self
            .eula
            .as_deref()
            .ok_or("共享服务端没有在运行，也没有给出 --eula")?;

        let base = Path::new(system_path)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| Path::new(".").to_path_buf());
        let _ = fs::create_dir_all(&base);
        let out = File::create(base.join("server.out")).map_err(|e| e.to_string())?;
        let err = File::create(base.join("server.err")).map_err(|e| e.to_string())?;

        let mut command = Command::new(binary);
        command
            .arg(format!("--socket={}", self.address))
            .arg("--multi-client")
            .arg(format!("--system-path={system_path}"))
            .arg(format!("--eula={eula}"))
            .arg(format!("--region={}", self.region))
            .arg(format!("--data-sharing={}", self.data_sharing));
        if let Some(idle) = &self.idle_timeout {
            command.arg(format!("--idle-timeout={idle}"));
        }
        if !self.jvm_options.is_empty() {
            command.env("IJ_JAVA_OPTIONS", self.jvm_options.join(" "));
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err));
        // SAFETY: `setsid` only touches the child, between fork and exec.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            unsafe {
                command.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
        }
        // Windows: a detached process that outlives the console this proxy
        // inherits from the IDE. `CREATE_NEW_PROCESS_GROUP` keeps Ctrl+C in the
        // IDE from reaching it.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }

        log(self.debug, &format!("启动 {binary} --socket={}", self.address));
        let child = command.spawn().map_err(|e| format!("启动 {binary} 失败：{e}"))?;
        // Dropping the handle keeps the process; we never wait on it.
        drop(child);
        Ok(())
    }

    /// A live connection to the shared server, starting it first if needed.
    pub fn connect_or_start(&self) -> Result<TcpStream, String> {
        if let Ok(stream) = self.probe() {
            log(self.debug, &format!("复用 {}", self.address));
            return Ok(stream);
        }

        let guard = self.acquire_lock()?;
        // Another proxy may have started the server while we waited for the lock.
        if let Ok(stream) = self.probe() {
            log(self.debug, &format!("复用（等锁后） {}", self.address));
            return Ok(stream);
        }
        self.spawn()?;
        drop(guard);

        let deadline = Instant::now() + Duration::from_secs(180);
        let mut announced = false;
        loop {
            match self.probe() {
                Ok(stream) => {
                    log(self.debug, &format!("已连接 {}", self.address));
                    return Ok(stream);
                }
                Err(_) if Instant::now() < deadline => {
                    if !announced {
                        log(self.debug, &format!("等待 {} 接受连接…", self.address));
                        announced = true;
                    }
                    thread::sleep(POLL);
                }
                Err(_) => {
                    return Err(format!(
                        "打了 180 秒也没等到 {} 接受连接；日志在 {}",
                        self.address,
                        Path::new(&self.lock_path())
                            .parent()
                            .unwrap_or(Path::new("/tmp"))
                            .join("server.err")
                            .display()
                    ));
                }
            }
        }
    }
}
