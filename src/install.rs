//! Putting `ij-lsp` on the project machine.
//!
//! Both platform binaries travel inside this plugin, because that is the only
//! road to a remote machine: the desktop pushes the plugin to the server, and
//! nothing else the plugin owns arrives there. The right one is written out and
//! made executable — the host's file API sets no mode bit and creates no
//! directory, so both of those go through the shell.
//!
//! Every command here runs the proxy *through* the shell rather than as a
//! program of its own: the host only starts programs a `process:` grant names,
//! and the grants name `bash` and `cmd`.

use openidea_plugin::host::{self, Command};
use openidea_plugin::{Error, ProcessOutput};

use crate::paths::{self, Paths};

/// The Linux build of the proxy.
pub const LINUX: &[u8] = include_bytes!("../assets/bin/ij-lsp-linux");
/// The Windows build of the proxy.
pub const WINDOWS: &[u8] = include_bytes!("../assets/bin/ij-lsp-windows.exe");

/// The bytes for this platform.
pub fn payload(paths: &Paths) -> &'static [u8] {
    if paths.windows { WINDOWS } else { LINUX }
}

/// Writes the binary and makes it runnable. Returns whether anything changed.
///
/// The write is skipped when the bytes already match: the proxy is also the
/// IDE's language server, so it is usually *running* while an upgrade arrives,
/// and writing over a running executable fails — `Text file busy` on Linux,
/// a sharing violation on Windows. The new bytes therefore land beside it and
/// are renamed into place, which running processes do not mind: they keep the
/// inode they started from. The new build takes over at the next start.
pub fn ensure(paths: &Paths) -> Result<bool, Error> {
    let payload = payload(paths);
    if let Ok(existing) = host::fs::read_bytes(&paths.binary()) {
        if existing == payload {
            make_runnable(paths)?;
            return Ok(false);
        }
    }
    build_dir(paths)?;
    let staged = paths::join(&paths.app_abs, if paths.windows { "bin/ij-lsp.new.exe" } else { "bin/ij-lsp.new" });
    host::fs::write_bytes(&staged, payload)?;
    swap(&staged, &paths.binary_abs())?;
    make_runnable(paths)?;
    verify(paths)?;
    Ok(true)
}

/// Replaces `to` with `from`, both absolute, when `to` may be running.
fn swap(from: &str, to: &str) -> Result<(), Error> {
    let script = if cfg!(windows) {
        "move /Y \"$1\" \"$2\" >nul && echo ok"
    } else {
        "chmod 755 -- \"$1\" && mv -f -- \"$1\" \"$2\" && echo ok"
    };
    let output = shell(script, &[from.to_owned(), to.to_owned()])?;
    if output.stdout.trim() == "ok" {
        return Ok(());
    }
    Err(Error::Failed(format!(
        "换不上 {to}：{}。代理正在运行，重开窗口后再试，或先停掉它",
        output.stderr.trim()
    )))
}

/// `mkdir -p` on the install directory; the host's file API creates none.
fn build_dir(paths: &Paths) -> Result<(), Error> {
    let dir = paths::join(&paths.app_abs, "bin");
    let output = shell("mkdir -p -- \"$1\" && test -d \"$1\" && printf ok", &[dir.clone()])?;
    if output.stdout.trim() != "ok" {
        return Err(Error::Failed(format!("建不了 {dir}：{}", output.stderr.trim())));
    }
    Ok(())
}

/// `chmod +x` on Unix; Windows needs nothing, and `cmd` has no such verb.
fn make_runnable(paths: &Paths) -> Result<(), Error> {
    if paths.windows {
        return Ok(());
    }
    let binary = paths.binary_abs();
    let output = shell("chmod 755 -- \"$1\" && test -x \"$1\" && printf ok", &[binary.clone()])?;
    if output.stdout.trim() != "ok" {
        return Err(Error::Failed(format!("{binary} 没有变成可执行文件：{}", output.stderr.trim())));
    }
    Ok(())
}

/// Asks the binary for its version, which also proves it runs on this machine.
fn verify(paths: &Paths) -> Result<(), Error> {
    let binary = paths.binary_abs();
    let output = shell("\"$1\" --version", &[binary.clone()])?;
    if !output.stdout.trim().starts_with("ij-lsp") {
        return Err(Error::Failed(format!(
            "{binary} 起不来：{}{}",
            output.stdout.trim(),
            output.stderr.trim()
        )));
    }
    Ok(())
}

/// Runs `script` under the platform shell, with `args` as `$1`, `$2`, …
pub fn shell(script: &str, args: &[String]) -> Result<ProcessOutput, Error> {
    host::run_captured(&shell_command(script, args), None, None, None)
}

/// The [`Command`] behind [`shell`], for callers that stream instead of capture.
pub fn shell_command(script: &str, args: &[String]) -> Command {
    if cfg!(windows) {
        // `cmd` has no positional parameters, so each `$N` is substituted inline.
        let mut line = script.to_owned();
        for (index, arg) in args.iter().enumerate() {
            line = line.replace(&format!("${}", index + 1), &format!("\"{arg}\""));
        }
        Command::new("cmd").arg("/C").arg(&line)
    } else {
        let mut command = Command::new("bash").arg("-c").arg(script).arg("ij-lsp");
        for arg in args {
            command = command.arg(arg);
        }
        command
    }
}
