//! Progress reporting. The build code never prints; it emits [`Event`]s to a
//! [`Reporter`], so the CLI, the helper and the GUI can all render them.

use serde::{Deserialize, Serialize};
use std::sync::mpsc::Sender;
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    /// A new high-level stage began (`index` of `total`, 1-based).
    Stage {
        index: usize,
        total: usize,
        name: String,
    },
    /// A line of output from a subprocess or a note from the builder.
    Log { line: String },
    /// Something was skipped or degraded but the build continues.
    Warning { message: String },
    /// The build finished; `output` is the produced artifact.
    Done { output: String },
}

pub trait Reporter: Send + Sync {
    fn emit(&self, event: Event);

    fn log(&self, line: impl Into<String>)
    where
        Self: Sized,
    {
        self.emit(Event::Log { line: line.into() });
    }
}

/// Reporter that forwards to an mpsc channel (used by the GUI).
pub struct ChannelReporter(Mutex<Sender<Event>>);

impl ChannelReporter {
    pub fn new(tx: Sender<Event>) -> Self {
        Self(Mutex::new(tx))
    }
}

impl Reporter for ChannelReporter {
    fn emit(&self, event: Event) {
        if let Ok(tx) = self.0.lock() {
            let _ = tx.send(event);
        }
    }
}

/// Reporter that discards everything.
pub struct NullReporter;
impl Reporter for NullReporter {
    fn emit(&self, _event: Event) {}
}

/// Reporter that records events (used in tests).
#[derive(Default)]
pub struct RecordingReporter(pub Mutex<Vec<Event>>);
impl Reporter for RecordingReporter {
    fn emit(&self, event: Event) {
        self.0.lock().unwrap().push(event);
    }
}
