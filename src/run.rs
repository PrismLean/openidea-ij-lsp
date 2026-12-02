//! Running `ij-lsp` through the one program the plugin is allowed to start.
//!
//! The manifest grants `process:bash` (and `process:cmd`), not a path: the host
//! pins a program it finds on `PATH` and refuses anything else, so the proxy is
//! always reached as an argument to the shell rather than as a program of its own.
//! `commands::command_line` builds that invocation; this module only runs it.

use openidea_plugin::host::{self, Command};
use openidea_plugin::{Error, ProcessOutput};

use crate::progress::Progress;

/// Runs a prepared command under a task, renewing its budget while it works.
///
/// The budget is a few seconds; every `report` or `is_cancelled` renews it, so a
/// download that takes minutes only stays alive because this loop keeps talking
/// to the host.
///
/// The caller passes the finished command, never a script: wrapping an already
/// wrapped `bash -c` again makes the inner shell read the inherited stdin and
/// block forever, which looks exactly like "the IDE is doing something slow".
pub fn run_streamed(
    cmd: Command,
    progress: &mut Progress,
    what: &str,
) -> Result<ProcessOutput, Error> {
    let child = host::start(&cmd, None)?;
    let mut stdout = String::new();
    let mut stderr = String::new();
    loop {
        if progress.cancelled() {
            let _ = child.kill();
            return Err(Error::Cancelled);
        }
        let chunk = child.wait(900)?;
        stdout.push_str(&chunk.stdout);
        stderr.push_str(&chunk.stderr);
        if let Some(status) = chunk.status {
            if status != 0 {
                return Err(Error::Failed(format!(
                    "{what}失败（退出码 {status}）：{}",
                    last_lines(&stderr, 6)
                )));
            }
            return Ok(ProcessOutput { status: Some(status), stdout, stderr });
        }
        // Long output would otherwise grow without bound.
        trim(&mut stdout);
        trim(&mut stderr);
        progress.note(what);
    }
}

/// Keeps the tail of a long stream; only the last lines are ever shown.
fn trim(text: &mut String) {
    const KEEP: usize = 32 * 1024;
    if text.len() > KEEP {
        let cut = text.len() - KEEP;
        let cut = (0..=cut).rev().find(|i| text.is_char_boundary(*i)).unwrap_or(0);
        text.drain(..cut);
    }
}

/// The last few non-empty lines, for a message or an error.
pub fn last_lines(text: &str, count: usize) -> String {
    let mut lines: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    if lines.len() > count {
        lines.drain(..lines.len() - count);
    }
    lines.join("\n")
}
