//! The privilege boundary. A front end (CLI or GUI) that must not run as root
//! talks to `janus-helper`, which does. They exchange one JSON object per line:
//! the client sends a [`Request`], the helper streams [`Message`]s back.
//!
//! The helper never trusts its client: [`validate_request`] checks everything
//! before any privileged work starts, and the commands that run are only those
//! `janus-core` itself builds.

use crate::event::{Event, Reporter};
use crate::runner::LocalRunner;
use crate::spec::{BuildSpec, Output};
use crate::{adapter, build, hybrid};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Build {
        spec: BuildSpec,
    },
    PersistAdd {
        spec: BuildSpec,
        target: PathBuf,
        grow_to_mib: Option<u64>,
    },
    /// Sent by the client while a job runs to stop it.
    Cancel,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "msg", rename_all = "snake_case")]
pub enum Message {
    Event {
        event: Event,
    },
    Finished {
        output: Option<String>,
        error: Option<String>,
    },
}

/// Directories the helper will never write into or build in.
const PROTECTED: &[&str] = &[
    "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/proc", "/run", "/sbin", "/sys",
    "/usr", "/var/lib", "/var/log",
];

/// A path the helper may create files under: absolute, no `..`, not a system directory.
pub fn safe_path(p: &Path) -> Result<()> {
    if !p.is_absolute() {
        bail!("{} must be an absolute path", p.display());
    }
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        bail!("{} must not contain '..'", p.display());
    }
    if p.components().count() < 3 {
        bail!("{} is too close to the filesystem root", p.display());
    }
    if PROTECTED.iter().any(|d| p.starts_with(d)) {
        bail!("{} is inside a protected system directory", p.display());
    }
    Ok(())
}

pub fn validate_request(req: &Request) -> Result<()> {
    match req {
        Request::Cancel => Ok(()),
        Request::Build { spec } => {
            spec.validate()?;
            let ad = adapter::get(&spec.distro)?;
            let suite = spec
                .suite
                .clone()
                .unwrap_or_else(|| ad.default_suite().to_string());
            adapter::SystemTarget::resolve_all(ad.as_ref(), &suite, &spec.variants, &spec.archs)?;
            safe_path(&spec.workdir).context("work directory")?;
            if let Some(m) = &spec.manifest {
                safe_path(m).context("manifest path")?;
            }
            match &spec.output {
                Output::Iso { path } | Output::Image { path, .. } => {
                    safe_path(path).context("output path")?
                }
                Output::Device { path } => {
                    if !path.starts_with("/dev/")
                        || path.components().any(|c| matches!(c, Component::ParentDir))
                    {
                        bail!("device path must be under /dev");
                    }
                    if spec.confirmed_device.as_deref() != Some(path.as_path()) {
                        bail!("device writes need the same path as confirmation");
                    }
                }
            }
            Ok(())
        }
        Request::PersistAdd { spec, target, .. } => {
            spec.validate()?;
            let ad = adapter::get(&spec.distro)?;
            let suite = spec
                .suite
                .clone()
                .unwrap_or_else(|| ad.default_suite().to_string());
            adapter::SystemTarget::resolve_all(ad.as_ref(), &suite, &spec.variants, &spec.archs)?;
            safe_path(&spec.workdir).context("work directory")?;
            if target.starts_with("/dev/") {
                if target
                    .components()
                    .any(|c| matches!(c, Component::ParentDir))
                {
                    bail!("device path must not contain '..'");
                }
                if spec.confirmed_device.as_deref() != Some(target.as_path()) {
                    bail!("modifying a device needs the same path as confirmation");
                }
            } else {
                safe_path(target).context("target")?;
            }
            Ok(())
        }
    }
}

fn send<W: Write>(w: &Mutex<W>, m: &Message) {
    if let Ok(mut w) = w.lock() {
        if let Ok(line) = serde_json::to_string(m) {
            let _ = writeln!(w, "{line}");
            let _ = w.flush();
        }
    }
}

/// Serve exactly one job: read a request line, run it, stream messages, finish.
/// End-of-input from the client cancels the job.
pub fn serve<R, W>(input: R, output: W) -> Result<()>
where
    R: BufRead + Send + 'static,
    W: Write + Send + 'static,
{
    let out = Arc::new(Mutex::new(output));
    let mut input = input;
    let mut line = String::new();
    input.read_line(&mut line)?;
    let finish = |output: Option<String>, error: Option<String>| {
        send(&out, &Message::Finished { output, error });
    };
    let req: Request = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(e) => {
            finish(None, Some(format!("bad request: {e}")));
            return Ok(());
        }
    };
    if let Err(e) = validate_request(&req) {
        finish(None, Some(format!("request refused: {e:#}")));
        return Ok(());
    }

    let cancel = Arc::new(AtomicBool::new(false));
    {
        let cancel = cancel.clone();
        thread::spawn(move || {
            // Any further line that parses as Cancel, or EOF, stops the job.
            let mut buf = String::new();
            loop {
                buf.clear();
                match input.read_line(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if matches!(
                            serde_json::from_str::<Request>(buf.trim()),
                            Ok(Request::Cancel)
                        ) {
                            break;
                        }
                    }
                }
            }
            cancel.store(true, Ordering::SeqCst);
        });
    }

    struct Shared<W: Write + Send>(Arc<Mutex<W>>);
    impl<W: Write + Send> Reporter for Shared<W> {
        fn emit(&self, event: Event) {
            send(&self.0, &Message::Event { event });
        }
    }
    let rep = Shared(out.clone());
    let runner = LocalRunner::with_cancel(cancel);
    let result: Result<String> = match req {
        Request::Build { spec } => {
            build::build(&runner, &rep, &spec).map(|p| p.display().to_string())
        }
        Request::PersistAdd {
            spec,
            target,
            grow_to_mib,
        } => (|| {
            let ad = adapter::get(&spec.distro)?;
            let ctx = adapter::Ctx {
                runner: &runner,
                rep: &rep,
                spec: &spec,
            };
            let names = hybrid::add_persistence(&ctx, ad.as_ref(), &target, grow_to_mib)?;
            Ok(names.join(","))
        })(),
        Request::Cancel => Ok(String::new()),
    };
    match result {
        Ok(o) => finish(Some(o), None),
        Err(e) => finish(None, Some(format!("{e:#}"))),
    }
    Ok(())
}

/// Run `request` through a helper process started with `helper_cmd`
/// (for example `["pkexec", "/usr/libexec/janus-helper"]`), forwarding its
/// events to `rep`. Setting `cancel` asks the helper to stop. Returns the
/// job's output string.
pub fn run_via_helper(
    helper_cmd: &[String],
    request: &Request,
    rep: &dyn Reporter,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<String> {
    let (prog, args) = helper_cmd
        .split_first()
        .ok_or_else(|| anyhow!("empty helper command"))?;
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| format!("starting helper `{prog}`"))?;
    let stdin = Arc::new(Mutex::new(child.stdin.take().unwrap()));
    let stdout = child.stdout.take().unwrap();
    {
        // Keep this handle open for the whole job: the helper treats EOF on
        // its input as "the client went away" and cancels.
        let mut w = stdin.lock().unwrap();
        writeln!(w, "{}", serde_json::to_string(request)?)?;
        w.flush()?;
    }

    // Forward a cancel request while the reader below blocks.
    let done = Arc::new(AtomicBool::new(false));
    let watcher = cancel.map(|c| {
        let done = done.clone();
        let stdin = stdin.clone();
        thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                if c.load(Ordering::SeqCst) {
                    if let Ok(mut w) = stdin.lock() {
                        let _ = writeln!(w, "{}", serde_json::to_string(&Request::Cancel).unwrap());
                        let _ = w.flush();
                    }
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
        })
    });

    let mut outcome: Option<Result<String>> = None;
    for line in BufReader::new(stdout).lines() {
        let line = line?;
        match serde_json::from_str::<Message>(&line) {
            Ok(Message::Event { event }) => rep.emit(event),
            Ok(Message::Finished { output, error }) => {
                outcome = Some(match error {
                    Some(e) => Err(anyhow!(e)),
                    None => Ok(output.unwrap_or_default()),
                });
                break;
            }
            Err(_) => rep.emit(Event::Log { line }),
        }
    }
    done.store(true, Ordering::SeqCst);
    if let Some(w) = watcher {
        let _ = w.join();
    }
    drop(stdin);
    let status = child.wait()?;
    outcome.unwrap_or_else(|| Err(anyhow!("helper exited ({status}) without a result")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::Persistence;
    use std::io::Cursor;

    fn spec(out: Output) -> BuildSpec {
        BuildSpec::new("ubuntu", out, "/var/tmp/janus/work".into())
    }

    // The helper validates absolute POSIX paths, so these tests run on Unix hosts only.
    #[test]
    #[cfg(unix)]
    fn safe_paths() {
        assert!(safe_path(Path::new("/home/me/out.iso")).is_ok());
        assert!(safe_path(Path::new("/var/tmp/janus/out.iso")).is_ok());
        for bad in [
            "relative/x",
            "/etc/passwd",
            "/usr/bin/x",
            "/boot/grub/a",
            "/",
            "/x",
            "/home/../etc/x",
            "/var/lib/dpkg/x",
        ] {
            assert!(safe_path(Path::new(bad)).is_err(), "accepted {bad}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn device_writes_need_confirmation() {
        let dev: PathBuf = "/dev/sdz".into();
        let mut s = spec(Output::Device { path: dev.clone() });
        assert!(validate_request(&Request::Build { spec: s.clone() }).is_err());
        s.confirmed_device = Some("/dev/sdy".into());
        assert!(validate_request(&Request::Build { spec: s.clone() }).is_err());
        s.confirmed_device = Some(dev);
        assert!(validate_request(&Request::Build { spec: s }).is_ok());
        // Device paths outside /dev are refused even if "confirmed".
        let mut s = spec(Output::Device {
            path: "/home/me/disk".into(),
        });
        s.confirmed_device = Some("/home/me/disk".into());
        assert!(validate_request(&Request::Build { spec: s }).is_err());
    }

    #[test]
    fn refuses_unsafe_outputs_and_unknown_distros() {
        let s = spec(Output::Iso {
            path: "/etc/cron.d/x.iso".into(),
        });
        assert!(validate_request(&Request::Build { spec: s }).is_err());
        let mut s = spec(Output::Iso {
            path: "/home/me/x.iso".into(),
        });
        s.distro = "nope".into();
        assert!(validate_request(&Request::Build { spec: s }).is_err());
        let mut s = spec(Output::Iso {
            path: "/home/me/x.iso".into(),
        });
        s.persistence = Persistence::Installed;
        assert!(validate_request(&Request::Build { spec: s }).is_err());
        let mut s = spec(Output::Iso {
            path: "/home/me/x.iso".into(),
        });
        s.variants = vec!["nonexistent".into()];
        assert!(validate_request(&Request::Build { spec: s }).is_err());
        let mut s = spec(Output::Iso {
            path: "/home/me/x.iso".into(),
        });
        s.manifest = Some("/etc/shadow".into());
        assert!(validate_request(&Request::Build { spec: s }).is_err());
    }

    #[test]
    fn serve_reports_refusals_as_finished_messages() {
        let s = spec(Output::Iso {
            path: "/etc/x.iso".into(),
        });
        let line = serde_json::to_string(&Request::Build { spec: s }).unwrap() + "\n";
        let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
        struct W(Arc<Mutex<Vec<u8>>>);
        impl Write for W {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        serve(Cursor::new(line.into_bytes()), W(buf.clone())).unwrap();
        let out = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        let m: Message = serde_json::from_str(out.lines().last().unwrap()).unwrap();
        match m {
            Message::Finished {
                output: None,
                error: Some(e),
            } => assert!(e.contains("refused"), "{e}"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn malformed_requests_are_rejected_not_panicked() {
        let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
        struct W(Arc<Mutex<Vec<u8>>>);
        impl Write for W {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        serve(
            Cursor::new(b"{\"op\":\"rm_rf\"}\n".to_vec()),
            W(buf.clone()),
        )
        .unwrap();
        let out = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert!(out.contains("bad request"), "{out}");
    }
}
