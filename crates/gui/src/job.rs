//! Runs a build through the privileged helper on a background thread and
//! hands progress to the UI over a channel. No UI code lives here.

use janus_core::event::{ChannelReporter, Event};
use janus_core::protocol::{run_via_helper, Request};
use janus_core::BuildSpec;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::thread;

pub enum Update {
    Event(Event),
    /// The job ended: the output path, or the reason it failed.
    Finished(Result<String, String>),
}

pub struct Job {
    pub rx: Receiver<Update>,
    cancel: Arc<AtomicBool>,
}

impl Job {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// Start `request` through `helper_cmd` (e.g. `["pkexec", "/usr/libexec/janus-helper"]`).
pub fn start(helper_cmd: Vec<String>, spec: BuildSpec) -> Job {
    let (tx, rx) = channel::<Update>();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    thread::spawn(move || {
        // Forward events as they arrive.
        let (etx, erx) = channel::<Event>();
        let fwd_tx = tx.clone();
        let fwd = thread::spawn(move || {
            for e in erx {
                if fwd_tx.send(Update::Event(e)).is_err() {
                    break;
                }
            }
        });
        let rep = ChannelReporter::new(etx);
        let result = run_via_helper(&helper_cmd, &Request::Build { spec }, &rep, Some(flag))
            .map_err(|e| format!("{e:#}"));
        drop(rep);
        let _ = fwd.join();
        let _ = tx.send(Update::Finished(result));
    });
    Job { rx, cancel }
}

/// The command that starts the privileged helper.
///
/// `JANUS_HELPER` overrides the helper path. The helper is started through
/// `pkexec` (polkit) unless `JANUS_NO_PKEXEC` is set, so this process never
/// needs to be root.
pub fn helper_command() -> Vec<String> {
    let path = std::env::var_os("JANUS_HELPER")
        .map(PathBuf::from)
        .or_else(|| {
            let installed = PathBuf::from("/usr/libexec/janus-helper");
            installed.exists().then_some(installed)
        })
        .or_else(|| {
            std::env::current_exe().ok().and_then(|e| {
                let sibling = e.parent()?.join("janus-helper");
                sibling.exists().then_some(sibling)
            })
        })
        .unwrap_or_else(|| PathBuf::from("/usr/libexec/janus-helper"));
    let mut cmd = Vec::new();
    if std::env::var_os("JANUS_NO_PKEXEC").is_none() {
        cmd.push("pkexec".to_string());
    }
    cmd.push(path.to_string_lossy().into_owned());
    cmd
}

/// Effective user id of this process, or `None` on a host without Unix user ids.
#[cfg(unix)]
pub fn effective_uid() -> Option<u32> {
    Some(rustix::process::geteuid().as_raw())
}

/// Effective user id of this process, or `None` on a host without Unix user ids.
#[cfg(not(unix))]
pub fn effective_uid() -> Option<u32> {
    None
}

/// The GUI must not run as root; the helper is the only privileged part.
pub fn running_as_root() -> bool {
    effective_uid() == Some(0) && std::env::var_os("JANUS_ALLOW_ROOT").is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use janus_core::{BuildSpec, Output};
    use std::time::Duration;

    fn spec() -> BuildSpec {
        BuildSpec::new(
            "ubuntu",
            Output::Iso {
                path: "/home/me/x.iso".into(),
            },
            "/home/me/w".into(),
        )
    }

    fn drain(job: &Job) -> Vec<Update> {
        let mut out = Vec::new();
        while let Ok(u) = job.rx.recv_timeout(Duration::from_secs(10)) {
            let done = matches!(u, Update::Finished(_));
            out.push(u);
            if done {
                break;
            }
        }
        out
    }

    #[test]
    #[cfg(unix)]
    fn forwards_events_then_the_result() {
        let script = r#"read l
echo '{"msg":"event","event":{"kind":"stage","index":1,"total":2,"name":"Checking host tools"}}'
echo '{"msg":"event","event":{"kind":"warning","message":"package x is not available for arm64; skipped"}}'
echo '{"msg":"finished","output":"/home/me/x.iso","error":null}'"#;
        let job = start(vec!["sh".into(), "-c".into(), script.into()], spec());
        let updates = drain(&job);
        assert!(matches!(
            updates.first(),
            Some(Update::Event(Event::Stage {
                index: 1,
                total: 2,
                ..
            }))
        ));
        assert!(updates
            .iter()
            .any(|u| matches!(u, Update::Event(Event::Warning { .. }))));
        assert!(matches!(updates.last(), Some(Update::Finished(Ok(p))) if p == "/home/me/x.iso"));
    }

    #[test]
    #[cfg(unix)]
    fn reports_a_failure_message() {
        let script = r#"read l
echo '{"msg":"finished","output":null,"error":"request refused: nope"}'"#;
        let job = start(vec!["sh".into(), "-c".into(), script.into()], spec());
        let updates = drain(&job);
        assert!(matches!(updates.last(), Some(Update::Finished(Err(e))) if e.contains("refused")));
    }

    #[test]
    fn a_missing_helper_is_an_error_not_a_hang() {
        let job = start(vec!["/nonexistent/janus-helper".into()], spec());
        let updates = drain(&job);
        assert!(matches!(updates.last(), Some(Update::Finished(Err(_)))));
    }

    #[test]
    #[cfg(unix)]
    fn cancel_is_forwarded_to_the_helper() {
        // The fake helper finishes only after it receives the Cancel line.
        let script = r#"read l
read c
echo '{"msg":"finished","output":null,"error":"cancelled"}'"#;
        let job = start(vec!["sh".into(), "-c".into(), script.into()], spec());
        job.cancel();
        let updates = drain(&job);
        assert!(matches!(updates.last(), Some(Update::Finished(Err(e))) if e == "cancelled"));
    }

    #[test]
    #[cfg(unix)]
    fn uid_is_readable() {
        assert!(effective_uid().is_some());
    }
}
