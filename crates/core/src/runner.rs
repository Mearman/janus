//! The single seam through which every external command is executed.
//!
//! All build code calls [`Runner::run`] instead of spawning processes itself.
//! [`LocalRunner`] executes directly (the caller must already be root for
//! privileged steps). The `helper` crate provides the same operations behind a
//! privilege boundary so the GUI itself never needs root.

use crate::event::{Event, Reporter};
use anyhow::{bail, Context, Result};
use std::io::{BufRead, BufReader};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<String>,
    /// Cleanup commands (unmounts) keep running after a cancel request.
    pub cleanup: bool,
}

impl Cmd {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            ..Default::default()
        }
    }
    /// Mark as cleanup work that must run even after the build was cancelled.
    pub fn cleanup(mut self) -> Self {
        self.cleanup = true;
        self
    }
    pub fn arg(mut self, a: impl AsRef<str>) -> Self {
        self.args.push(a.as_ref().to_string());
        self
    }
    pub fn args<I, S>(mut self, it: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.args
            .extend(it.into_iter().map(|s| s.as_ref().to_string()));
        self
    }
    pub fn path(self, p: &Path) -> Self {
        self.arg(p.to_string_lossy())
    }
    pub fn env(mut self, k: &str, v: &str) -> Self {
        self.env.push((k.into(), v.into()));
        self
    }
    pub fn cwd(mut self, p: &Path) -> Self {
        self.cwd = Some(p.to_string_lossy().into_owned());
        self
    }
    pub fn display(&self) -> String {
        let mut s = self.program.clone();
        for a in &self.args {
            s.push(' ');
            if a.contains(' ') {
                s.push_str(&format!("'{a}'"));
            } else {
                s.push_str(a);
            }
        }
        s
    }
}

pub trait Runner: Send + Sync {
    /// Run to completion, streaming output lines to `rep`. Errors on non-zero exit.
    fn run(&self, rep: &dyn Reporter, cmd: &Cmd) -> Result<()>;

    /// Run and capture stdout (stderr is streamed to `rep`).
    fn capture(&self, rep: &dyn Reporter, cmd: &Cmd) -> Result<String>;
}

/// Runs commands directly. If `cancel` is set and becomes true, the running
/// command's process group is killed and the call fails with "cancelled".
#[derive(Default, Clone)]
pub struct LocalRunner {
    pub cancel: Option<Arc<AtomicBool>>,
}

impl LocalRunner {
    pub fn with_cancel(cancel: Arc<AtomicBool>) -> Self {
        Self {
            cancel: Some(cancel),
        }
    }

    fn cancelled(&self, cmd: &Cmd) -> bool {
        !cmd.cleanup
            && self
                .cancel
                .as_ref()
                .is_some_and(|c| c.load(Ordering::SeqCst))
    }

    fn spawn(cmd: &Cmd) -> Result<std::process::Child> {
        let mut c = Command::new(&cmd.program);
        c.args(&cmd.args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::null());
        // Own process group, so a cancel can stop the whole tree (apt -> dpkg -> ...).
        #[cfg(unix)]
        c.process_group(0);
        for (k, v) in &cmd.env {
            c.env(k, v);
        }
        if let Some(d) = &cmd.cwd {
            c.current_dir(d);
        }
        c.spawn()
            .with_context(|| format!("failed to start `{}`", cmd.program))
    }

    fn drive(&self, rep: &dyn Reporter, cmd: &Cmd, capture: bool) -> Result<String> {
        if self.cancelled(cmd) {
            bail!("cancelled");
        }
        rep.emit(Event::Log {
            line: format!("$ {}", cmd.display()),
        });
        let mut child = Self::spawn(cmd)?;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::channel::<(bool, String)>();
        let tx2 = tx.clone();
        let t1 = thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(|l| l.ok()) {
                let _ = tx.send((true, line));
            }
        });
        let t2 = thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(|l| l.ok()) {
                let _ = tx2.send((false, line));
            }
        });
        let mut captured = String::new();
        let mut tail: Vec<String> = Vec::new();
        let mut was_cancelled = false;
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok((is_out, line)) => {
                    if is_out && capture {
                        captured.push_str(&line);
                        captured.push('\n');
                    } else {
                        rep.emit(Event::Log { line: line.clone() });
                    }
                    tail.push(line);
                    if tail.len() > 15 {
                        tail.remove(0);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.cancelled(cmd) {
                        was_cancelled = true;
                        // Negative pid = the whole process group.
                        let _ = Command::new("kill")
                            .args(["-KILL", "--", &format!("-{}", child.id())])
                            .status();
                        let _ = child.kill();
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        let _ = t1.join();
        let _ = t2.join();
        let status = child.wait()?;
        if was_cancelled {
            bail!("cancelled");
        }
        if !status.success() {
            bail!("`{}` failed ({status})\n{}", cmd.display(), tail.join("\n"));
        }
        Ok(captured)
    }
}

impl Runner for LocalRunner {
    fn run(&self, rep: &dyn Reporter, cmd: &Cmd) -> Result<()> {
        self.drive(rep, cmd, false).map(|_| ())
    }
    fn capture(&self, rep: &dyn Reporter, cmd: &Cmd) -> Result<String> {
        self.drive(rep, cmd, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::RecordingReporter;

    #[test]
    fn captures_stdout_and_reports_failure() {
        let rep = RecordingReporter::default();
        let r = LocalRunner::default();
        let out = r.capture(&rep, &Cmd::new("echo").arg("hi")).unwrap();
        assert_eq!(out.trim(), "hi");
        let err = r.run(&rep, &Cmd::new("sh").args(["-c", "echo boom >&2; exit 3"]));
        let msg = format!("{:#}", err.unwrap_err());
        assert!(msg.contains("boom"), "{msg}");
    }

    #[cfg(unix)]
    #[test]
    fn cancel_kills_the_whole_process_group_and_skips_new_commands() {
        let flag = Arc::new(AtomicBool::new(false));
        let r = LocalRunner::with_cancel(flag.clone());
        let rep = RecordingReporter::default();
        let f2 = flag.clone();
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            f2.store(true, Ordering::SeqCst);
        });
        let start = std::time::Instant::now();
        // The shell starts a child sleep; both must die.
        let res = r.run(&rep, &Cmd::new("sh").args(["-c", "sleep 30 & sleep 30"]));
        t.join().unwrap();
        assert!(format!("{:#}", res.unwrap_err()).contains("cancelled"));
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "cancel must be prompt"
        );
        // New work is refused, but cleanup still runs.
        assert!(r.run(&rep, &Cmd::new("true")).is_err());
        assert!(r.run(&rep, &Cmd::new("true").cleanup()).is_ok());
    }
}
