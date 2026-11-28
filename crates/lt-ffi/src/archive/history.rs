//! Each session's archive runs, kept in its store (`.lt/archive-history.json`) so the
//! popover's chart and figures survive a relaunch, and travel with the session like
//! the rest of its archive state.
//!
//! Best effort, never in the way: a missing, unreadable or garbled file is an empty
//! history (one bad entry drops only that entry), and a history that can't be written
//! never fails a run. The file comes from the session folder, so it is
//! read as untrusted input: a regular file (no link), [`READ_MAX`] at most, known
//! outcomes only, texts cut to [`TEXT_MAX`]. At most [`MAX_HISTORY`] runs are kept;
//! the oldest go first.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::ArchiveRun;

/// Store-relative path of the history.
pub(super) const HISTORY_REL: &str = ".lt/archive-history.json";
/// Runs kept per session.
pub(super) const MAX_HISTORY: usize = 200;
/// The largest history file read (200 runs take about 60 KB).
const READ_MAX: u64 = 1024 * 1024;
/// The longest session name or message kept, in characters.
const TEXT_MAX: usize = 300;
const VERSION: u32 = 1;
/// What a saved run can say about itself ("busy" is never saved: nothing ran).
const OUTCOMES: &[&str] = &[
    "succeeded",
    "incomplete",
    "failed",
    "offline",
    "cancelled",
    "not responding",
];

/// One saved run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct HistoryRun {
    /// The target it archived to (`ArchiveConfig::target_key`).
    pub target: String,
    pub session: String,
    pub trigger: String,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub started_ms: i64,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<u64>,
}

#[derive(Serialize)]
struct FileOut<'a> {
    version: u32,
    runs: &'a [HistoryRun],
}

#[derive(Deserialize)]
struct FileIn {
    #[serde(default)]
    runs: Vec<serde_json::Value>,
}

fn cut(s: &str) -> String {
    s.chars().take(TEXT_MAX).collect()
}

impl HistoryRun {
    /// `run` as saved for `target`; `None` for a run that is never saved ("busy").
    pub(super) fn new(run: &ArchiveRun, target: &str) -> Option<Self> {
        Self {
            target: target.to_owned(),
            session: run.session.clone(),
            trigger: run.trigger.clone(),
            outcome: run.outcome.clone(),
            message: run.message.clone(),
            started_ms: run.started_ms,
            duration_ms: run.duration_ms,
            bytes: run.bytes_transferred,
            files: run.files_transferred,
            checked: run.files_checked,
        }
        .sane()
    }

    /// A known outcome, texts cut to length; `None` otherwise.
    fn sane(mut self) -> Option<Self> {
        if !OUTCOMES.contains(&self.outcome.as_str()) {
            return None;
        }
        self.session = cut(&self.session);
        self.trigger = cut(&self.trigger);
        self.message = self.message.as_deref().map(cut);
        Some(self)
    }

    /// As the overview shows it (no warnings, problems or raw detail are kept).
    pub(super) fn to_run(&self) -> ArchiveRun {
        ArchiveRun {
            session: self.session.clone(),
            trigger: self.trigger.clone(),
            outcome: self.outcome.clone(),
            message: self.message.clone(),
            started_ms: self.started_ms,
            duration_ms: self.duration_ms,
            bytes_transferred: self.bytes,
            files_transferred: self.files,
            files_checked: self.checked,
            ..ArchiveRun::default()
        }
    }
}

/// The history saved in `store`, oldest first (empty when there is none, or it
/// can't be read).
pub(super) fn load(store: &Path) -> Vec<HistoryRun> {
    let Some(file) = lt_fsutil::read_regular_capped(&store.join(HISTORY_REL), READ_MAX, false)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<FileIn>(&bytes).ok())
    else {
        return Vec::new();
    };
    let mut runs: Vec<HistoryRun> = file
        .runs
        .into_iter()
        .filter_map(|v| serde_json::from_value::<HistoryRun>(v).ok()?.sane())
        .collect();
    runs.sort_by_key(|r| r.started_ms);
    let extra = runs.len().saturating_sub(MAX_HISTORY);
    runs.drain(..extra);
    runs
}

/// Add `run` to `runs` (dropping the oldest past [`MAX_HISTORY`]) and save them in
/// `store` atomically. A failed write only loses the saved copy (the next run
/// tries again with everything in `runs`).
pub(super) fn record(store: &Path, runs: &mut Vec<HistoryRun>, run: HistoryRun) {
    runs.push(run);
    let extra = runs.len().saturating_sub(MAX_HISTORY);
    runs.drain(..extra);
    save(store, runs);
}

/// Save `runs` in `store` (temp, fsync, rename). Best effort, like the saved
/// state: a store that can't be written only loses its history.
pub(super) fn save(store: &Path, runs: &[HistoryRun]) {
    if let Ok(bytes) = serde_json::to_vec(&FileOut {
        version: VERSION,
        runs,
    }) {
        let _ = super::write_atomic(&store.join(HISTORY_REL), &bytes);
    }
}

#[cfg(test)]
mod tests;
