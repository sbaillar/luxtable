use super::*;

fn run(started_ms: i64, outcome: &str) -> HistoryRun {
    HistoryRun {
        target: "/Volumes/pics/Luxtable".into(),
        session: "Trip".into(),
        trigger: "changes".into(),
        outcome: outcome.into(),
        message: None,
        started_ms,
        duration_ms: 2_000,
        bytes: Some(4_000_000),
        files: Some(2),
        checked: Some(100),
    }
}

fn store() -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir(t.path().join(".lt")).unwrap();
    t
}

#[test]
fn runs_survive_a_reload_in_order() {
    let t = store();
    assert!(load(t.path()).is_empty(), "no file: no history");
    let mut runs = Vec::new();
    record(t.path(), &mut runs, run(1_000, "succeeded"));
    let mut failed = run(2_000, "failed");
    (failed.bytes, failed.files, failed.checked) = (None, None, None);
    failed.message = Some("The archive disk is full.".into());
    record(t.path(), &mut runs, failed);
    assert_eq!(load(t.path()), runs);
    // What is written: a version and the runs, unknown figures left out.
    let text = std::fs::read_to_string(t.path().join(HISTORY_REL)).unwrap();
    assert!(text.starts_with("{\"version\":1,"), "{text}");
    assert_eq!(text.matches("\"bytes\"").count(), 1, "{text}");
    // Nothing but the history itself is left in the store (temp renamed away).
    let names: Vec<_> = std::fs::read_dir(t.path().join(".lt"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["archive-history.json"]);
    // Out of order on disk (edited by hand): sorted by start.
    let swapped = FileOut {
        version: 1,
        runs: &[runs[1].clone(), runs[0].clone()],
    };
    std::fs::write(
        t.path().join(HISTORY_REL),
        serde_json::to_vec(&swapped).unwrap(),
    )
    .unwrap();
    assert_eq!(load(t.path()), runs);
}

#[test]
fn only_the_newest_runs_are_kept() {
    let t = store();
    let mut runs = Vec::new();
    for i in 0..(MAX_HISTORY as i64 + 5) {
        record(t.path(), &mut runs, run(i, "succeeded"));
    }
    assert_eq!(runs.len(), MAX_HISTORY);
    assert_eq!(runs[0].started_ms, 5, "the five oldest went first");
    assert_eq!(load(t.path()), runs);
    // A longer file (another version, or edited) is cut to the newest on load.
    let many: Vec<_> = (0..300).map(|i| run(i, "succeeded")).collect();
    save(t.path(), &many);
    let loaded = load(t.path());
    assert_eq!(loaded.len(), MAX_HISTORY);
    assert_eq!(loaded[0].started_ms, 100);
    assert_eq!(loaded.last().unwrap().started_ms, 299);
}

#[test]
fn a_garbled_file_is_an_empty_history_and_bad_entries_are_dropped() {
    let t = store();
    let path = t.path().join(HISTORY_REL);
    for junk in [&b"not json"[..], b"{\"runs\": 7}", b"[1,2]", b""] {
        std::fs::write(&path, junk).unwrap();
        assert!(load(t.path()).is_empty(), "{junk:?}");
    }
    // It is replaced by the next run.
    let mut runs = load(t.path());
    record(t.path(), &mut runs, run(5, "succeeded"));
    assert_eq!(load(t.path()), [run(5, "succeeded")]);
    // Entries that aren't runs, or a run that never ran, are dropped; long texts cut.
    let long = "x".repeat(1_000);
    let json = serde_json::json!({
        "version": 9,
        "runs": [
            {"nonsense": true},
            {"target": "t", "session": "S", "trigger": "changes", "outcome": "busy",
             "started_ms": 1, "duration_ms": 0},
            {"target": "t", "session": long, "trigger": "changes", "outcome": "rm -rf",
             "started_ms": 2, "duration_ms": 0},
            {"target": "t", "session": long, "trigger": "changes", "outcome": "incomplete",
             "message": long, "started_ms": 3, "duration_ms": -1},
            {"target": "t", "session": long, "trigger": "changes", "outcome": "incomplete",
             "message": long, "started_ms": 4, "duration_ms": 10, "extra": 1}
        ]
    });
    std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    let loaded = load(t.path());
    assert_eq!(loaded.len(), 1, "{loaded:?}");
    assert_eq!(loaded[0].started_ms, 4);
    assert_eq!(loaded[0].session.chars().count(), TEXT_MAX);
    assert_eq!(
        loaded[0].message.as_ref().unwrap().chars().count(),
        TEXT_MAX
    );
    assert_eq!(loaded[0].bytes, None);
}

#[test]
fn links_and_huge_files_are_not_read_and_an_unwritable_store_is_no_failure() {
    let t = store();
    let elsewhere = t.path().join("elsewhere.json");
    save(t.path(), &[run(1, "succeeded")]);
    std::fs::rename(t.path().join(HISTORY_REL), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, t.path().join(HISTORY_REL)).unwrap();
    assert!(load(t.path()).is_empty(), "a link is not followed");
    std::fs::remove_file(t.path().join(HISTORY_REL)).unwrap();
    std::fs::write(
        t.path().join(HISTORY_REL),
        vec![b' '; READ_MAX as usize + 1],
    )
    .unwrap();
    assert!(load(t.path()).is_empty(), "too large");
    // A store that is a file: nothing can be written, nothing fails.
    let file = t.path().join("not-a-folder");
    std::fs::write(&file, b"x").unwrap();
    let mut runs = Vec::new();
    record(&file, &mut runs, run(1, "succeeded"));
    assert_eq!(runs.len(), 1, "kept in memory");
    assert_eq!(load(&file), []);
}

#[test]
fn ffi_runs_map_both_ways() {
    let ffi = ArchiveRun {
        session: "Trip".into(),
        trigger: "on demand".into(),
        outcome: "incomplete".into(),
        message: None,
        detail: Some("rsync: raw".into()),
        started_ms: 42,
        duration_ms: 1_500,
        warnings: vec!["w".into()],
        problems: vec!["a.ARW: unreadable".into()],
        bytes_transferred: Some(10),
        files_transferred: Some(1),
        files_checked: Some(3),
    };
    let saved = HistoryRun::new(&ffi, "/t").unwrap();
    assert_eq!(saved.target, "/t");
    assert_eq!(
        (saved.bytes, saved.files, saved.checked),
        (Some(10), Some(1), Some(3))
    );
    // Back: the figures, without the lists or the raw detail.
    let back = saved.to_run();
    assert_eq!(
        back,
        ArchiveRun {
            detail: None,
            warnings: vec![],
            problems: vec![],
            ..ffi.clone()
        }
    );
    // "busy" never ran: it is not saved.
    let busy = ArchiveRun {
        outcome: "busy".into(),
        ..ffi
    };
    assert!(HistoryRun::new(&busy, "/t").is_none());
}
