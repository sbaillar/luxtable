use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_executor::block_on;
use lt_archive::{CommandOutput, CommandRunner, CommandSpec, SystemClock, SystemRunner, VolumeId};
use lt_core::FileHash;
use lt_session::{ImageMetaLite, Session};

use super::*;
use crate::jobs::CancelToken;
use crate::session::{Probe, SessionHandle, open_in_place, open_session};

fn config(target: &Path, lock_dir: &Path) -> ArchiveConfig {
    ArchiveConfig {
        enabled: true,
        target: target.to_string_lossy().into_owned(),
        interval_secs: 3600,
        debounce_secs: 0,
        lock_dir: Some(lock_dir.to_string_lossy().into_owned()),
        check_timeout_ms: 2000,
        rsync_path: None,
        archive_rejected: true,
        // As the app does when the user confirms the target.
        target_volume: archive_volume_identity(target.to_string_lossy().into_owned()),
        object_store: None,
    }
}

fn manager(
    cfg: ArchiveConfig,
    check: Arc<CheckFn>,
    runner: Arc<dyn CommandRunner>,
    rsync: PathBuf,
) -> Arc<ArchiveManager> {
    ArchiveManager::with(
        cfg,
        check,
        runner,
        vec![rsync],
        Arc::new(SystemClock::default()),
    )
    .unwrap()
}

fn manager_t(
    cfg: ArchiveConfig,
    check: Arc<CheckFn>,
    runner: Arc<dyn CommandRunner>,
    rsync: PathBuf,
    timing: Timing,
) -> Arc<ArchiveManager> {
    ArchiveManager::with_timing(
        cfg,
        check,
        runner,
        vec![rsync],
        Arc::new(SystemClock::default()),
        timing,
    )
    .unwrap()
}

/// Where a session's archive landed (its claimed folder).
fn dest_of(m: &ArchiveManager, target: &Path, name: &str) -> PathBuf {
    let st = m.status().unwrap();
    let s = st
        .sessions
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no session {name}: {st:?}"));
    target.join(s.archive_folder.as_deref().expect("claimed folder"))
}

fn hash(p: &Path) -> FileHash {
    FileHash(*blake3::hash(&fs::read(p).unwrap()).as_bytes())
}

/// An imported (internal) session named `name` under `parent` holding `files`
/// under `Capture/`, opened through the exported `open_session`.
fn internal_session(parent: &Path, name: &str, files: &[PathBuf]) -> Arc<SessionHandle> {
    let root = parent.join(name);
    let mut s = Session::create(&root, name).unwrap();
    let mut items = Vec::new();
    for f in files {
        let rel = format!("Capture/{}", f.file_name().unwrap().to_string_lossy());
        fs::copy(f, root.join(&rel)).unwrap();
        items.push((
            rel.clone(),
            hash(&root.join(&rel)),
            ImageMetaLite::default(),
        ));
    }
    s.add_originals(items).unwrap();
    drop(s);
    block_on(open_session(
        root.to_string_lossy().into_owned(),
        CancelToken::new(),
    ))
    .unwrap()
}

/// Real samples, or small stand-ins when `samples/` is absent.
fn originals(dir: &Path) -> Vec<PathBuf> {
    let s = lt_testdata::samples_with_ext("ARW");
    if !s.is_empty() {
        return s;
    }
    (0..3)
        .map(|i| {
            let p = dir.join(format!("S{i}.ARW"));
            fs::write(&p, vec![i as u8; 4096 + i]).unwrap();
            p
        })
        .collect()
}

fn wait(what: &str, secs: u64, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while !cond() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn runs(m: &ArchiveManager) -> Vec<ArchiveRun> {
    m.status().unwrap().runs
}

// ------------------------------------------------------------ target check ---

#[test]
fn target_checks_report_available_missing_and_empty() {
    let t = tempfile::tempdir().unwrap();
    let ok = check_with(t.path(), None, Duration::from_secs(2), Arc::new(real_check));
    assert!(
        ok.available && !ok.timed_out && ok.fs_type.as_deref() == Some("apfs"),
        "{ok:?}"
    );
    assert_eq!(ok.kind.as_deref(), Some("local"));
    // A local folder (on this Mac's disk) must exist, even on the volume it was
    // confirmed on: only a mounted volume's missing folder is created by a run (the
    // check itself creates nothing). Outside /Volumes with no recorded volume it is
    // offline (review N3).
    let nope = t.path().join("nope");
    let missing = check_with(
        &nope,
        VolumeId::of(&nope),
        Duration::from_secs(2),
        Arc::new(real_check),
    );
    assert!(!missing.available && !missing.timed_out, "{missing:?}");
    assert!(
        missing.reason.as_deref().unwrap().contains("doesn't exist"),
        "{missing:?}"
    );
    let unrecorded = check_with(&nope, None, Duration::from_secs(2), Arc::new(real_check));
    assert!(!unrecorded.available, "{unrecorded:?}");
    assert!(!nope.exists());
    let empty = check_with(
        Path::new(""),
        None,
        Duration::from_secs(2),
        Arc::new(real_check),
    );
    assert_eq!(empty.reason.as_deref(), Some("no archive target set"));
    // /Volumes/<name> must be a mount: a missing share is "not mounted".
    let share = check_with(
        Path::new("/Volumes/lt-no-such-share/Luxtable"),
        None,
        Duration::from_secs(2),
        Arc::new(real_check),
    );
    assert!(share.reason.unwrap().contains("not mounted"));
    let t2 = tempfile::tempdir().unwrap();
    let r = block_on(check_archive_target(
        t2.path().to_string_lossy().into_owned(),
        2000,
        CancelToken::new(),
    ))
    .unwrap();
    assert!(r.available);
}

/// A hung mount (the check never returns) costs the caller only the timeout,
/// and later checks of the same path don't pile up threads.
#[test]
fn a_hung_target_check_returns_after_the_timeout() {
    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (g, c) = (gate.clone(), calls.clone());
    let hang: Arc<CheckFn> = Arc::new(move |_p: &Path, _: Option<&VolumeId>| {
        c.fetch_add(1, Ordering::SeqCst);
        let (m, cv) = &*g;
        let mut open = m.lock().unwrap();
        while !*open {
            open = cv.wait(open).unwrap();
        }
        Ok(None)
    });
    let p = Path::new("/private/tmp/lt-hung-mount-test");
    let t0 = Instant::now();
    let r = check_with(p, None, Duration::from_millis(200), hang.clone());
    let took = t0.elapsed();
    assert!(r.timed_out && !r.available, "{r:?}");
    assert!(took < Duration::from_millis(600), "{took:?}");
    // Still stuck: answered at once, no second thread.
    let t1 = Instant::now();
    let again = check_with(p, None, Duration::from_secs(5), hang.clone());
    assert!(again.timed_out && t1.elapsed() < Duration::from_millis(100));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // The mount answers: the stuck thread finishes, the next check works.
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    wait("stuck check to finish", 5, || {
        !lock(in_flight()).contains(p)
    });
    assert!(check_with(p, None, Duration::from_secs(2), hang).available);
}

// ------------------------------------------------------------ archive runs ---

fn rsyncs() -> Vec<PathBuf> {
    lt_archive::rsync::DEFAULT_RSYNC_PATHS
        .iter()
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .collect()
}

/// Real rsync (Homebrew rsync 3 and Apple's openrsync, whichever exist) into
/// a temp target: originals + sidecars + a DB snapshot land, the live DB
/// doesn't; a second run changes nothing.
#[test]
fn after_import_archives_with_every_installed_rsync() {
    let found = rsyncs();
    assert!(!found.is_empty(), "no rsync on this Mac");
    for rsync in found {
        let t = tempfile::tempdir().unwrap();
        let files = originals(t.path());
        let h = internal_session(t.path(), "2026-09-26 Trip", &files);
        let target = t.path().join("archive");
        fs::create_dir(&target).unwrap();
        let m = manager(
            config(&target, &t.path().join("locks")),
            Arc::new(real_check),
            Arc::new(SystemRunner),
            rsync.clone(),
        );
        assert!(m.register_session(h.clone()).unwrap());
        let t0 = Instant::now();
        m.after_import(h.clone(), files.len() as u64).unwrap();
        wait("archive run", 120, || !runs(&m).is_empty());
        let took = t0.elapsed();
        let run = runs(&m)[0].clone();
        assert_eq!(
            (run.outcome.as_str(), run.trigger.as_str()),
            ("succeeded", "on demand"),
            "{run:?}"
        );
        eprintln!(
            "ARC6 archive {} files with {}: {took:?} (run {} ms)",
            files.len(),
            rsync.display(),
            run.duration_ms
        );
        let dest = dest_of(&m, &target, "2026-09-26 Trip");
        assert!(
            dest.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("2026-09-26 Trip ("),
            "{dest:?}"
        );
        for f in &files {
            let name = f.file_name().unwrap();
            assert_eq!(
                fs::read(dest.join("Capture").join(name)).unwrap(),
                fs::read(f).unwrap()
            );
        }
        assert!(
            dest.join(lt_archive::SNAPSHOT_REL).is_file(),
            "DB snapshot archived"
        );
        let live_db = fs::read_dir(&dest)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().ends_with(".ltsession"));
        assert!(!live_db, "the live index is never copied");
        let st = m.status().unwrap();
        assert!(st.target.available);
        assert!(
            st.rsync
                .as_deref()
                .unwrap()
                .contains(&rsync.to_string_lossy().into_owned())
        );
        let s = &st.sessions[0];
        assert!(s.last_success_ms.is_some() && s.pending_changes == 0 && !s.running);
        // Sync now: nothing new, still succeeds.
        m.sync_now().unwrap();
        wait("second run", 60, || runs(&m).len() >= 2);
        assert_eq!(runs(&m)[0].outcome, "succeeded");
        assert!(m.shutdown(5000).unwrap());
    }
}

#[test]
fn an_offline_target_queues_changes_and_status_stays_instant() {
    let t = tempfile::tempdir().unwrap();
    let files = originals(t.path());
    let h = internal_session(t.path(), "S", &files[..1]);
    // Offline = the volume isn't mounted (simulated through the check seam: a missing
    // folder on a mounted volume is created, not offline).
    let mounted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seam = Arc::clone(&mounted);
    let check: Arc<CheckFn> = Arc::new(move |p: &Path, v: Option<&VolumeId>| {
        if seam.load(std::sync::atomic::Ordering::SeqCst) {
            real_check(p, v)
        } else {
            Err(format!("{} is not mounted", p.display()))
        }
    });
    let m = manager(
        config(&t.path().join("not-mounted"), t.path()),
        check,
        Arc::new(SystemRunner),
        PathBuf::from("/usr/bin/rsync"),
    );
    m.after_import(h.clone(), 3).unwrap();
    wait("target check", 10, || {
        m.status().unwrap().target.reason.as_deref() != Some("checking…")
    });
    let t0 = Instant::now();
    let st = m.status().unwrap();
    let took = t0.elapsed();
    eprintln!("ARC6 status() with an offline target: {took:?}");
    assert!(took < Duration::from_millis(20));
    assert!(!st.target.available && !st.target.timed_out);
    assert!(st.runs.is_empty(), "nothing runs against an offline target");
    assert_eq!(st.sessions[0].pending_changes, 3);
    // The volume appears (mounted, with the archive folder): the queued archive runs.
    // (A local folder must exist; only a mounted volume's folder is created.)
    fs::create_dir(t.path().join("not-mounted")).unwrap();
    mounted.store(true, std::sync::atomic::Ordering::SeqCst);
    wait("archive after the target came back", 60, || {
        !runs(&m).is_empty()
    });
    assert_eq!(runs(&m)[0].outcome, "succeeded");
    assert!(m.shutdown(5000).unwrap());
}

/// The driver's check of a hung mount is bounded too: status, "Sync now" and
/// shutdown all answer while the mount never does.
#[test]
fn a_hung_mount_never_blocks_status_or_shutdown() {
    let t = tempfile::tempdir().unwrap();
    let files = originals(t.path());
    let h = internal_session(t.path(), "S", &files[..1]);
    let release = Arc::new(AtomicBool::new(false));
    let r = release.clone();
    let hang: Arc<CheckFn> = Arc::new(move |_p: &Path, _: Option<&VolumeId>| {
        while !r.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
        Err("released".into())
    });
    let mut cfg = config(&t.path().join("hung-share"), t.path());
    cfg.check_timeout_ms = 150;
    let m = manager(
        cfg,
        hang,
        Arc::new(SystemRunner),
        PathBuf::from("/usr/bin/rsync"),
    );
    m.after_import(h, 1).unwrap();
    wait("timed-out check", 10, || {
        m.status().unwrap().target.timed_out
    });
    let t0 = Instant::now();
    m.sync_now().unwrap();
    let st = m.status().unwrap();
    assert!(
        t0.elapsed() < Duration::from_millis(20),
        "{:?}",
        t0.elapsed()
    );
    assert!(st.runs.is_empty() && st.target.reason.unwrap().contains("respond"));
    let t1 = Instant::now();
    assert!(
        m.shutdown(3000).unwrap(),
        "driver stops while the mount hangs"
    );
    eprintln!("ARC6 shutdown with a hung mount: {:?}", t1.elapsed());
    release.store(true, Ordering::SeqCst);
}

/// An rsync that would run forever: quitting kills it; the run is "cancelled"
/// (not a failure) and the changes stay pending.
struct Endless {
    started: AtomicBool,
}

impl CommandRunner for Endless {
    fn run(
        &self,
        cmd: &CommandSpec,
        on_line: &mut dyn FnMut(&str),
        cancel: &AtomicBool,
    ) -> io::Result<CommandOutput> {
        if cmd.args.iter().any(|a| a == "--version") {
            on_line("rsync  version 3.4.1  protocol version 32");
            return Ok(CommandOutput {
                code: Some(0),
                stderr: String::new(),
            });
        }
        if cmd.args.iter().any(|a| a == "--dry-run") {
            // The parallel copy's listing: nothing new, so the main pass runs alone.
            return Ok(CommandOutput {
                code: Some(0),
                stderr: String::new(),
            });
        }
        self.started.store(true, Ordering::SeqCst);
        on_line("  1,000  10%  1.00MB/s  0:00:09 (xfr#1, to-chk=5/8)");
        while !cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(CommandOutput {
            code: None,
            stderr: String::new(),
        })
    }
}

/// The popover's Stop: the run ends as "cancelled", and although the changes
/// are still pending (and the debounce is over) nothing starts until Sync Now.
#[test]
fn stopping_cancels_the_run_and_waits_to_be_asked_again() {
    let t = tempfile::tempdir().unwrap();
    let files = originals(t.path());
    let h = internal_session(t.path(), "S", &files[..1]);
    let target = t.path().join("archive");
    fs::create_dir(&target).unwrap();
    let fake = t.path().join("rsync");
    fs::write(&fake, b"").unwrap();
    let runner = Arc::new(Endless {
        started: AtomicBool::new(false),
    });
    let m = manager(
        config(&target, t.path()),
        Arc::new(real_check),
        runner.clone(),
        fake,
    );
    m.after_import(h, 2).unwrap();
    wait("rsync start", 10, || runner.started.load(Ordering::SeqCst));
    m.stop_sync().unwrap();
    wait("the run to end", 10, || {
        runs(&m).first().is_some_and(|r| r.outcome == "cancelled")
    });
    let s = m.status().unwrap().sessions[0].clone();
    assert!(!s.running && s.pending_changes == 2, "{s:?}");
    runner.started.store(false, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !runner.started.load(Ordering::SeqCst),
        "nothing starts on its own after Stop"
    );
    assert_eq!(runs(&m).len(), 1);
    m.sync_now().unwrap();
    wait("Sync Now to start a run", 10, || {
        runner.started.load(Ordering::SeqCst)
    });
    assert!(m.shutdown(3000).unwrap());
}

#[test]
fn quitting_cancels_a_running_archive() {
    let t = tempfile::tempdir().unwrap();
    let files = originals(t.path());
    let h = internal_session(t.path(), "S", &files[..1]);
    let target = t.path().join("archive");
    fs::create_dir(&target).unwrap();
    let fake = t.path().join("rsync");
    fs::write(&fake, b"").unwrap();
    let runner = Arc::new(Endless {
        started: AtomicBool::new(false),
    });
    let m = manager(
        config(&target, t.path()),
        Arc::new(real_check),
        runner.clone(),
        fake,
    );
    m.after_import(h, 2).unwrap();
    wait("rsync start", 10, || runner.started.load(Ordering::SeqCst));
    wait("progress", 10, || {
        m.status().unwrap().sessions[0].percent == Some(10)
    });
    let s = m.status().unwrap().sessions[0].clone();
    assert!(s.running && s.bytes_per_sec == Some(1e6) && s.eta_secs == Some(9));
    assert!(m.status().unwrap().rsync.unwrap().contains("rsync 3.4.1"));
    let t0 = Instant::now();
    assert!(m.shutdown(3000).unwrap());
    assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
    let run = runs(&m)[0].clone();
    assert_eq!(run.outcome, "cancelled", "{run:?}");
    assert_eq!(
        m.status().unwrap().sessions[0].pending_changes,
        2,
        "still pending"
    );
    // A second shutdown is a no-op.
    assert!(m.shutdown(10).unwrap());
}

#[test]
fn failures_are_recorded_with_backoff_and_a_missing_rsync_is_reported() {
    let t = tempfile::tempdir().unwrap();
    let files = originals(t.path());
    let h = internal_session(t.path(), "S", &files[..1]);
    let target = t.path().join("archive");
    fs::create_dir(&target).unwrap();
    let m = manager(
        config(&target, t.path()),
        Arc::new(real_check),
        Arc::new(SystemRunner),
        t.path().join("no-rsync-here"),
    );
    m.after_import(h, 1).unwrap();
    wait("failed run", 20, || !runs(&m).is_empty());
    let st = m.status().unwrap();
    assert_eq!(st.runs[0].outcome, "failed");
    assert!(st.rsync_error.is_some() && st.rsync.is_none());
    assert_eq!(
        fs::read_dir(&target).unwrap().count(),
        0,
        "nothing is claimed on the target without rsync"
    );
    let s = &st.sessions[0];
    assert!(s.consecutive_failures == 1 && s.retry_in_ms.is_some() && s.last_error.is_some());
    assert!(m.shutdown(3000).unwrap());
}

/// A folder opened in place on a card (store elsewhere) is never archived:
/// nothing may be written into it, not even the DB snapshot.
#[test]
fn a_session_on_a_card_is_not_archived() {
    let t = tempfile::tempdir().unwrap();
    let card = t.path().join("card");
    fs::create_dir(&card).unwrap();
    for f in originals(t.path()).iter().take(2) {
        fs::copy(f, card.join(f.file_name().unwrap())).unwrap();
    }
    let before = fs::read_dir(&card).unwrap().count();
    let probe = Probe {
        volume_ok: |_| Err("read-only card".into()),
        ..Probe::RAW
    };
    let fb = t.path().join("store");
    let h = Arc::new(
        open_in_place(&card, Some(&fb), None, &probe, &|| false, &mut |_, _, _| {}).unwrap(),
    );
    let target = t.path().join("archive");
    fs::create_dir(&target).unwrap();
    let m = manager(
        config(&target, t.path()),
        Arc::new(real_check),
        Arc::new(SystemRunner),
        PathBuf::from("/usr/bin/rsync"),
    );
    assert!(!m.register_session(h.clone()).unwrap());
    m.after_import(h.clone(), 5).unwrap();
    m.note_changes(h.clone(), 5).unwrap();
    m.sync_now().unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let st = m.status().unwrap();
    assert_eq!(st.runs.len(), 0);
    assert!(
        st.sessions[0]
            .not_archivable
            .as_deref()
            .unwrap()
            .contains("card")
    );
    assert_eq!(st.sessions[0].pending_changes, 0);
    assert_eq!(
        fs::read_dir(&card).unwrap().count(),
        before,
        "card untouched"
    );
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    // Closing it just drops it.
    m.session_closed(h).unwrap();
    wait("closed session dropped", 10, || {
        m.status().unwrap().sessions.is_empty()
    });
    assert!(m.shutdown(3000).unwrap());
}

#[test]
fn session_close_archives_then_drops_and_config_keeps_pending() {
    let t = tempfile::tempdir().unwrap();
    let files = originals(t.path());
    let h = internal_session(t.path(), "S", &files[..1]);
    let target = t.path().join("archive");
    let mut cfg = config(&target, t.path());
    cfg.enabled = false;
    cfg.debounce_secs = 3600;
    let m = manager(
        cfg.clone(),
        Arc::new(real_check),
        Arc::new(SystemRunner),
        PathBuf::from("/usr/bin/rsync"),
    );
    m.note_changes(h.clone(), 4).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(runs(&m).is_empty(), "disabled");
    // New settings: enabled, target created; the 4 pending changes carry over.
    fs::create_dir(&target).unwrap();
    cfg.enabled = true;
    m.set_config(cfg).unwrap();
    assert_eq!(m.status().unwrap().sessions[0].pending_changes, 4);
    std::thread::sleep(Duration::from_millis(300));
    assert!(runs(&m).is_empty(), "debounced");
    m.session_closed(h).unwrap();
    wait("close archive", 60, || !runs(&m).is_empty());
    let run = runs(&m)[0].clone();
    assert_eq!(
        (run.outcome.as_str(), run.trigger.as_str()),
        ("succeeded", "session closed")
    );
    wait("dropped", 10, || m.status().unwrap().sessions.is_empty());
    assert!(m.shutdown(3000).unwrap());
}

/// A session reopened (a new handle for the same folder) keeps one schedule.
#[test]
fn a_reopened_session_keeps_one_entry() {
    let t = tempfile::tempdir().unwrap();
    let files = originals(t.path());
    let h1 = internal_session(t.path(), "S", &files[..1]);
    let h2 = block_on(open_session(h1.root().unwrap(), CancelToken::new())).unwrap();
    assert!(!Arc::ptr_eq(&h1, &h2));
    let mut cfg = config(&t.path().join("archive"), t.path());
    cfg.enabled = false;
    let m = manager(
        cfg,
        Arc::new(real_check),
        Arc::new(SystemRunner),
        PathBuf::from("/usr/bin/rsync"),
    );
    m.note_changes(h1, 2).unwrap();
    m.note_changes(h2.clone(), 3).unwrap();
    let st = m.status().unwrap();
    assert_eq!(st.sessions.len(), 1);
    assert_eq!(st.sessions[0].pending_changes, 5);
    assert!(m.register_session(h2).unwrap());
    assert_eq!(m.status().unwrap().sessions.len(), 1);
    assert!(m.shutdown(3000).unwrap());
}

// ------------------------------------------------ round A fixes (review) ---

fn fast() -> Timing {
    Timing {
        offline_base: Duration::from_millis(200),
        offline_max: Duration::from_millis(800),
        idle_check: Duration::from_millis(300),
        stall_probe: Duration::from_millis(300),
        stall_hard_progress: Duration::from_secs(1),
        stall_hard_quiet: Duration::from_secs(1),
    }
}

fn counting(check: Arc<CheckFn>) -> (Arc<CheckFn>, Arc<std::sync::atomic::AtomicUsize>) {
    let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let n2 = n.clone();
    (
        Arc::new(move |p: &Path, v: Option<&VolumeId>| {
            n2.fetch_add(1, Ordering::SeqCst);
            check(p, v)
        }),
        n,
    )
}

/// A-H1: an original rsync can't read makes the run "incomplete", never
/// "succeeded": the file is listed with its reason, the error and the
/// pending changes stay (retried); once readable, a clean run clears it.
#[test]
fn an_unreadable_original_is_incomplete_not_archived() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::geteuid().is_root() {
        return;
    }
    for rsync in rsyncs() {
        let t = tempfile::tempdir().unwrap();
        let files = originals(t.path());
        let h = internal_session(t.path(), "S", &files[..2]);
        let name = files[1].file_name().unwrap().to_owned();
        let bad = t.path().join("S/Capture").join(&name);
        fs::set_permissions(&bad, fs::Permissions::from_mode(0o000)).unwrap();
        let target = t.path().join("target");
        fs::create_dir_all(&target).unwrap();
        let m = manager(
            config(&target, t.path()),
            Arc::new(real_check),
            Arc::new(SystemRunner),
            rsync.clone(),
        );
        m.after_import(h.clone(), 2).unwrap();
        wait("run", 60, || !runs(&m).is_empty());
        let st = m.status().unwrap();
        let (run, s) = (&st.runs[0], &st.sessions[0]);
        assert_eq!(run.outcome, "incomplete", "{}: {run:?}", rsync.display());
        let want = format!("Capture/{}: ", name.to_string_lossy());
        assert!(
            run.problems.len() == 1 && run.problems[0].starts_with(&want),
            "{}: {:?}",
            rsync.display(),
            run.problems
        );
        assert!(run.problems[0].contains("Permission denied"));
        assert_eq!(s.problems, run.problems);
        assert!(s.last_error.as_deref().unwrap().contains("not archived"));
        assert!(s.pending_changes > 0 && s.retry_in_ms.is_some() && s.last_success_ms.is_none());
        let dest = dest_of(&m, &target, "S");
        assert!(!dest.join("Capture").join(&name).exists());
        assert!(
            dest.join("Capture")
                .join(files[0].file_name().unwrap())
                .exists()
        );
        // Fixed: the retry ("Sync now" skips the backoff) is clean.
        fs::set_permissions(&bad, fs::Permissions::from_mode(0o644)).unwrap();
        m.sync_now().unwrap();
        wait("clean run", 60, || runs(&m)[0].outcome == "succeeded");
        let s = m.status().unwrap().sessions[0].clone();
        assert!(s.problems.is_empty() && s.last_error.is_none() && s.pending_changes == 0);
        assert!(dest.join("Capture").join(&name).exists());
        assert!(m.shutdown(3000).unwrap());
    }
}

/// An rsync stuck in uninterruptible I/O (a mount gone stale after the
/// check): blocks forever and ignores cancel. Only runs touching
/// `hung_src` hang; everything else goes to the real rsync.
struct Stuck {
    hung_src: String,
    real: SystemRunner,
    entered: AtomicBool,
}

impl CommandRunner for Stuck {
    fn run(
        &self,
        cmd: &CommandSpec,
        on_line: &mut dyn FnMut(&str),
        cancel: &AtomicBool,
    ) -> io::Result<CommandOutput> {
        if cmd
            .args
            .iter()
            .any(|a| a.to_string_lossy().starts_with(&self.hung_src))
        {
            self.entered.store(true, Ordering::SeqCst);
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
        self.real.run(cmd, on_line, cancel)
    }
}

/// A-H2: a run that stops responding is detached by the watchdog: it is
/// reported "not responding", the target is checked again, another session
/// still archives, and quitting is prompt.
#[test]
fn a_stuck_run_is_detached_and_other_sessions_keep_archiving() {
    let Some(rsync) = rsyncs()
        .into_iter()
        .find(|p| p.to_string_lossy().contains("homebrew"))
        .or_else(|| rsyncs().into_iter().next())
    else {
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let files = originals(t.path());
    let a = internal_session(t.path(), "A", &files[..1]);
    let b = internal_session(t.path(), "B", &files[..1]);
    let target = t.path().join("target");
    fs::create_dir_all(&target).unwrap();
    let runner = Arc::new(Stuck {
        hung_src: t.path().join("A").to_string_lossy().into_owned(),
        real: SystemRunner,
        entered: AtomicBool::new(false),
    });
    let (check, checks) = counting(Arc::new(real_check));
    let m = manager_t(
        config(&target, t.path()),
        check,
        runner.clone(),
        rsync,
        fast(),
    );
    m.after_import(a, 1).unwrap();
    wait("stuck run", 20, || runner.entered.load(Ordering::SeqCst));
    let n0 = checks.load(Ordering::SeqCst);
    m.after_import(b, 1).unwrap();
    wait("not responding", 20, || {
        runs(&m).iter().any(|r| r.outcome == "not responding")
    });
    let st = m.status().unwrap();
    let sa = st.sessions.iter().find(|s| s.name == "A").unwrap();
    assert!(sa.not_responding && sa.running, "{sa:?}");
    let nr = runs(&m)
        .into_iter()
        .find(|r| r.outcome == "not responding")
        .unwrap();
    assert!(nr.message.unwrap().contains("will be retried"));
    // B archives although A's rsync never returns.
    wait("B archived", 60, || {
        runs(&m)
            .iter()
            .any(|r| r.session == "B" && r.outcome == "succeeded")
    });
    assert!(
        checks.load(Ordering::SeqCst) > n0,
        "the target is checked again"
    );
    let t0 = Instant::now();
    assert!(m.shutdown(2000).unwrap(), "nothing left to wait for");
    assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
}

/// A-H2: a silent run whose target stops answering the (bounded) check is
/// detached with that reason, before the hard limit.
#[test]
fn a_silent_run_on_a_hung_target_is_detached_after_a_probe() {
    let t = tempfile::tempdir().unwrap();
    let files = originals(t.path());
    let a = internal_session(t.path(), "A", &files[..1]);
    let target = t.path().join("target");
    fs::create_dir_all(&target).unwrap();
    let runner = Arc::new(Stuck {
        hung_src: t.path().join("A").to_string_lossy().into_owned(),
        real: SystemRunner,
        entered: AtomicBool::new(false),
    });
    // Healthy until the run starts, then every check hangs.
    let hang = Arc::new(AtomicBool::new(false));
    let h2 = hang.clone();
    let release = Arc::new(AtomicBool::new(false));
    let r2 = release.clone();
    let check: Arc<CheckFn> = Arc::new(move |p: &Path, v: Option<&VolumeId>| {
        while h2.load(Ordering::SeqCst) && !r2.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
        real_check(p, v)
    });
    let mut cfg = config(&target, t.path());
    cfg.check_timeout_ms = 100;
    let timing = Timing {
        stall_hard_progress: Duration::from_secs(600),
        stall_hard_quiet: Duration::from_secs(600),
        ..fast()
    };
    let m = manager_t(
        cfg,
        check,
        runner.clone(),
        PathBuf::from("/usr/bin/rsync"),
        timing,
    );
    m.after_import(a, 1).unwrap();
    wait("stuck run", 20, || runner.entered.load(Ordering::SeqCst));
    hang.store(true, Ordering::SeqCst);
    wait("detached", 20, || {
        runs(&m).iter().any(|r| r.outcome == "not responding")
    });
    let r = runs(&m)
        .into_iter()
        .find(|r| r.outcome == "not responding")
        .unwrap();
    assert!(
        r.message.unwrap().contains("target is not responding"),
        "probe reason"
    );
    assert!(m.status().unwrap().target.timed_out);
    let t0 = Instant::now();
    assert!(m.shutdown(2000).unwrap());
    assert!(t0.elapsed() < Duration::from_secs(1));
    release.store(true, Ordering::SeqCst);
}

/// A-H3: two sessions with the same folder name archive into their own
/// folders (claimed with a marker, recorded in each store), never over each
/// other; a legacy `<name>` folder holding a session's files is adopted.
#[test]
fn sessions_with_the_same_name_get_their_own_archive_folders() {
    let t = tempfile::tempdir().unwrap();
    let files = originals(t.path());
    fs::create_dir_all(t.path().join("p1")).unwrap();
    fs::create_dir_all(t.path().join("p2")).unwrap();
    let a = internal_session(&t.path().join("p1"), "Trip", &files[..1]);
    let alt = t.path().join("alt");
    fs::create_dir_all(&alt).unwrap();
    let same = alt.join(files[0].file_name().unwrap());
    fs::write(&same, b"DIFFERENT CONTENT").unwrap();
    let b = internal_session(&t.path().join("p2"), "Trip", std::slice::from_ref(&same));
    let target = t.path().join("target");
    fs::create_dir_all(&target).unwrap();
    let m = manager(
        config(&target, t.path()),
        Arc::new(real_check),
        Arc::new(SystemRunner),
        rsyncs()[0].clone(),
    );
    m.after_import(a.clone(), 1).unwrap();
    wait("a", 60, || {
        runs(&m).iter().any(|r| r.outcome == "succeeded")
    });
    m.after_import(b, 1).unwrap();
    wait("b", 60, || {
        runs(&m).iter().filter(|r| r.outcome == "succeeded").count() >= 2
    });
    let st = m.status().unwrap();
    let folders: Vec<String> = st
        .sessions
        .iter()
        .map(|s| s.archive_folder.clone().unwrap())
        .collect();
    assert_eq!(folders.len(), 2);
    assert_ne!(folders[0], folders[1]);
    let name = files[0].file_name().unwrap();
    let got: Vec<Vec<u8>> = folders
        .iter()
        .map(|f| fs::read(target.join(f).join("Capture").join(name)).unwrap())
        .collect();
    assert_eq!(got[0], fs::read(&files[0]).unwrap(), "A's original intact");
    assert_eq!(got[1], b"DIFFERENT CONTENT");
    assert!(!target.join("Trip/.lt-archive-trash").exists());
    // Recorded in each session's store; a relaunch keeps the folder.
    let stored: ArchiveIdentity = serde_json::from_slice(
        &fs::read(Path::new(&a.root().unwrap()).join(IDENTITY_REL)).unwrap(),
    )
    .unwrap();
    assert_eq!(stored.folder.as_deref(), Some(folders[0].as_str()));
    assert_eq!(
        fs::read_to_string(
            target
                .join(&folders[0])
                .join(lt_archive::ARCHIVE_OWNER_FILE)
        )
        .unwrap(),
        stored.id
    );
    assert!(m.shutdown(3000).unwrap());

    // Legacy: an archive made before per-session folders (`<target>/Trip`)
    // holding A's files is adopted; nothing there is removed.
    let legacy_target = t.path().join("legacy");
    let old = legacy_target.join("Trip");
    fs::create_dir_all(old.join("Capture")).unwrap();
    let src = Path::new(&a.root().unwrap()).join("Capture").join(name);
    fs::copy(&src, old.join("Capture").join(name)).unwrap();
    fs::File::options()
        .write(true)
        .open(old.join("Capture").join(name))
        .unwrap()
        .set_modified(fs::metadata(&src).unwrap().modified().unwrap())
        .unwrap();
    fs::write(old.join("keep.txt"), b"x").unwrap();
    // A fresh identity (as for a session archived by the previous version).
    fs::remove_file(Path::new(&a.root().unwrap()).join(IDENTITY_REL)).unwrap();
    let m = manager(
        config(&legacy_target, t.path()),
        Arc::new(real_check),
        Arc::new(SystemRunner),
        rsyncs()[0].clone(),
    );
    m.after_import(a, 1).unwrap();
    wait("legacy run", 60, || !runs(&m).is_empty());
    assert_eq!(runs(&m)[0].outcome, "succeeded", "{:?}", runs(&m));
    assert_eq!(
        m.status().unwrap().sessions[0].archive_folder.as_deref(),
        Some("Trip"),
        "adopted"
    );
    assert!(old.join("keep.txt").exists());
    assert!(m.shutdown(3000).unwrap());
    // Identity files: a corrupt one is replaced; an unusable store is an error.
    let store = t.path().join("store");
    fs::create_dir_all(store.join(".lt")).unwrap();
    fs::write(store.join(IDENTITY_REL), b"{nope").unwrap();
    let id = load_identity(&store, None).unwrap();
    assert_eq!(id.id.len(), 16);
    assert_eq!(load_identity(&store, None).unwrap(), id, "stable");
    let file = t.path().join("plain");
    fs::write(&file, b"x").unwrap();
    assert!(load_identity(&file, None).is_err());
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().flatten() {
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dest);
        } else {
            fs::copy(e.path(), &dest).unwrap();
        }
    }
}

/// A session folder duplicated in Finder carries the original's `.lt/archive.json`
/// (its id and its archive folder) and its "archived" state. The copy is archived
/// on its own, into its own folder: the original's archive is never written to.
#[test]
fn a_duplicated_session_folder_gets_its_own_archive() {
    let t = tempfile::tempdir().unwrap();
    let files = originals(t.path());
    fs::create_dir_all(t.path().join("p1")).unwrap();
    let a = internal_session(&t.path().join("p1"), "Trip", &files[..1]);
    let target = t.path().join("target");
    fs::create_dir_all(&target).unwrap();
    let locks = t.path().join("locks");
    let start = || {
        manager(
            config(&target, &locks),
            Arc::new(real_check),
            Arc::new(SystemRunner),
            rsyncs()[0].clone(),
        )
    };
    let m = start();
    m.after_import(a.clone(), 1).unwrap();
    wait("the original", 60, || {
        runs(&m).iter().any(|r| r.outcome == "succeeded")
    });
    let a_root = PathBuf::from(a.root().unwrap());
    let a_folder = m.status().unwrap().sessions[0]
        .archive_folder
        .clone()
        .unwrap();
    let a_id = load_identity(&a_root, None).unwrap();
    assert_eq!(a_id.folder.as_deref(), Some(a_folder.as_str()));
    assert!(m.shutdown(3000).unwrap());
    drop(m);

    // Duplicate it, then change the copy's original (so a shared archive folder
    // would show: the archived file replaced, the old one in the trash).
    let b_root = t.path().join("p2/Trip");
    copy_dir(&a_root, &b_root);
    let name = files[0].file_name().unwrap();
    fs::write(b_root.join("Capture").join(name), b"THE COPY'S OWN").unwrap();
    assert_eq!(
        archived_as(&b_root).map(|(id, _)| id),
        Some(a_id.id.clone()),
        "as copied"
    );
    let b = block_on(open_session(
        b_root.to_string_lossy().into_owned(),
        CancelToken::new(),
    ))
    .unwrap();
    let m = start();
    assert!(m.register_session(a.clone()).unwrap());
    // Only registered: its copied state said "archived", and it isn't.
    assert!(m.register_session(b.clone()).unwrap());
    let of = |m: &ArchiveManager, root: &Path| {
        m.status()
            .unwrap()
            .sessions
            .into_iter()
            .find(|s| Path::new(&s.source) == root)
            .unwrap()
    };
    assert_eq!(of(&m, &b_root).last_success_ms, None);
    assert!(of(&m, &a_root).last_success_ms.is_some());
    wait("the copy", 60, || of(&m, &b_root).last_success_ms.is_some());
    let b_folder = of(&m, &b_root).archive_folder.unwrap();
    assert_ne!(b_folder, a_folder, "two archives, never one");
    let b_id = load_identity(&b_root, None).unwrap();
    assert_ne!(b_id.id, a_id.id);
    assert_eq!(b_id.folder.as_deref(), Some(b_folder.as_str()));
    assert_eq!(load_identity(&a_root, None).unwrap(), a_id, "untouched");
    // The copy's run history starts with its own runs, not the original's.
    let a_history = history::load(&a_root);
    let b_history = history::load(&b_root);
    assert_eq!(a_history.len(), 1, "{a_history:?}");
    assert!(!b_history.is_empty() && !b_history.contains(&a_history[0]));
    // The original's archive is as it was: nothing replaced, nothing in its trash.
    assert_eq!(
        fs::read(target.join(&a_folder).join("Capture").join(name)).unwrap(),
        fs::read(&files[0]).unwrap()
    );
    let trash = target.join(&a_folder).join(".lt-archive-trash");
    let trashed: usize = fs::read_dir(&trash).map_or(0, |rd| {
        rd.flatten()
            .map(|e| fs::read_dir(e.path()).unwrap().count())
            .sum()
    });
    assert_eq!(trashed, 0, "nothing of the original's was replaced");
    assert_eq!(
        fs::read(target.join(&b_folder).join("Capture").join(name)).unwrap(),
        b"THE COPY'S OWN"
    );
    assert_eq!(
        fs::read_to_string(target.join(&a_folder).join(lt_archive::ARCHIVE_OWNER_FILE)).unwrap(),
        a_id.id
    );
    assert!(m.shutdown(3000).unwrap());
    // A relaunch changes nothing: each keeps its id and folder.
    assert_eq!(load_identity(&b_root, Some(&locks)).unwrap(), b_id);
    assert_eq!(load_identity(&a_root, Some(&locks)).unwrap(), a_id);
}

/// Whose an archive id is: the store this Mac has it recorded for. A copy of that
/// store gets its own; a store that moved keeps it.
#[test]
fn an_archive_id_belongs_to_one_store() {
    let t = tempfile::tempdir().unwrap();
    let homes = t.path().join("support/locks");
    let store = |name: &str| {
        let s = t.path().join(name);
        fs::create_dir_all(s.join(".lt")).unwrap();
        s
    };
    let a = store("A");
    let id = load_identity(&a, Some(&homes)).unwrap();
    let mut with_folder = id.clone();
    with_folder.folder = Some("A (1234)".into());
    save_identity(&a, &with_folder).unwrap();
    assert_eq!(load_identity(&a, Some(&homes)).unwrap(), with_folder);
    // Another spelling of the same folder is the same store.
    let alias = t.path().join("alias");
    std::os::unix::fs::symlink(&a, &alias).unwrap();
    assert_eq!(load_identity(&alias, Some(&homes)).unwrap(), with_folder);
    assert_eq!(load_identity(&a, Some(&homes)).unwrap(), with_folder);
    // A copy, while the original is there: its own id, no archive folder.
    let b = store("B");
    fs::copy(a.join(IDENTITY_REL), b.join(IDENTITY_REL)).unwrap();
    let (theirs, copied) = settle_home(&homes, &b, read_identity(&b).unwrap().unwrap()).unwrap();
    assert!(copied);
    assert_ne!(theirs.id, with_folder.id);
    assert_eq!(theirs.folder, None);
    assert_eq!(read_identity(&b).unwrap(), Some(theirs.clone()), "saved");
    assert_eq!(
        load_identity(&b, Some(&homes)).unwrap(),
        theirs,
        "and stays"
    );
    assert_eq!(load_identity(&a, Some(&homes)).unwrap(), with_folder);
    // Moved (to another disk, say: the old folder is gone): it keeps its archive.
    let moved = t.path().join("Moved");
    fs::rename(&a, &moved).unwrap();
    assert_eq!(load_identity(&moved, Some(&homes)).unwrap(), with_folder);
    // A copy made before the move, opened after it, is still a copy.
    let late = store("Late");
    fs::copy(moved.join(IDENTITY_REL), late.join(IDENTITY_REL)).unwrap();
    let got = load_identity(&late, Some(&homes)).unwrap();
    assert_ne!(got.id, with_folder.id);
    assert_eq!(got.folder, None);
    // The recorded home holds another id now: not a copy of it.
    let c = store("C");
    let c_id = load_identity(&c, Some(&homes)).unwrap();
    let d = store("D");
    fs::copy(c.join(IDENTITY_REL), d.join(IDENTITY_REL)).unwrap();
    fs::remove_file(c.join(IDENTITY_REL)).unwrap();
    assert_ne!(load_identity(&c, Some(&homes)).unwrap().id, c_id.id);
    assert_eq!(load_identity(&d, Some(&homes)).unwrap().id, c_id.id);
    // A record that can't be kept only loses the check.
    let file = t.path().join("file");
    fs::write(&file, b"x").unwrap();
    let e = store("E");
    let e_id = load_identity(&e, Some(&file)).unwrap();
    let f = store("F");
    fs::copy(e.join(IDENTITY_REL), f.join(IDENTITY_REL)).unwrap();
    assert_eq!(load_identity(&f, Some(&file)).unwrap().id, e_id.id);
}

/// `.lt/archive.json` comes with the session folder: only a hex id and a plain
/// folder name are taken from it.
#[test]
fn an_identity_file_is_not_taken_on_its_word() {
    let t = tempfile::tempdir().unwrap();
    let store = t.path().join("S");
    fs::create_dir_all(store.join(".lt")).unwrap();
    let write = |json: &str| fs::write(store.join(IDENTITY_REL), json).unwrap();
    write(r#"{"id":"abc123","folder":"Trip (abc123)"}"#);
    assert_eq!(
        archived_as(&store),
        Some(("abc123".into(), "Trip (abc123)".into()))
    );
    for folder in ["../Other", "/Volumes/photos", "a/b", "..", "."] {
        write(&format!(r#"{{"id":"abc123","folder":"{folder}"}}"#));
        assert_eq!(archived_as(&store), None, "{folder}");
        let id = load_identity(&store, None).unwrap();
        assert_eq!((id.id.as_str(), id.folder), ("abc123", None), "{folder}");
    }
    for id in ["", "../x", "not hex"] {
        write(&format!(r#"{{"id":"{id}","folder":"Trip"}}"#));
        assert_eq!(archived_as(&store), None, "{id}");
    }
    assert_eq!(read_identity(&store).unwrap(), None);
    // Not a regular file of a sane size: no identity (a new one is made).
    write(&"x".repeat(IDENTITY_READ_MAX as usize + 1));
    assert_eq!(read_identity(&store).unwrap(), None);
    assert_eq!(load_identity(&store, None).unwrap().id.len(), 16);
    assert_eq!(archived_as(&t.path().join("missing")), None);
}

/// A-H4: a settings change keeps the failure state (last error, failures,
/// backoff); only target/schedule changes touch the schedulers at all.
#[test]
fn a_settings_change_keeps_the_failure_state() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let files = originals(t.path());
    let h = internal_session(t.path(), "S", &files[..1]);
    let target = t.path().join("target");
    fs::create_dir_all(&target).unwrap();
    let fake = t.path().join("fake-rsync");
    fs::write(
        &fake,
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'rsync  version 3.4.1  protocol version 32'; exit 0; fi\n\
         echo 'rsync: [receiver] mkstemp failed: No space left on device (28)' >&2\nexit 11\n",
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let cfg = config(&target, t.path());
    let m = manager(
        cfg.clone(),
        Arc::new(real_check),
        Arc::new(SystemRunner),
        fake,
    );
    m.after_import(h, 1).unwrap();
    wait("failed run", 30, || {
        runs(&m).iter().any(|r| r.outcome == "failed")
    });
    let before = m.status().unwrap().sessions[0].clone();
    // N1c: in words; rsync's own text only as the detail.
    let human = before.last_error.clone().unwrap();
    assert!(
        human.starts_with("The archive disk is full (")
            && human.ends_with(" free) — 1 file not archived."),
        "{human}"
    );
    assert!(!human.contains("rsync"), "{human}");
    assert!(
        before
            .last_error_detail
            .as_deref()
            .unwrap()
            .contains("No space left")
    );
    let run = runs(&m)
        .into_iter()
        .find(|r| r.outcome == "failed")
        .unwrap();
    assert_eq!(run.message.as_deref(), Some(human.as_str()));
    assert!(run.detail.unwrap().contains("No space left"));
    for next in [
        ArchiveConfig {
            interval_secs: 1800,
            ..cfg.clone()
        },
        ArchiveConfig {
            check_timeout_ms: 3000,
            ..cfg.clone()
        },
        ArchiveConfig {
            target: t.path().join("target2").to_string_lossy().into_owned(),
            ..cfg.clone()
        },
    ] {
        m.set_config(next).unwrap();
        let after = m.status().unwrap().sessions[0].clone();
        assert_eq!(after.last_error, before.last_error);
        assert_eq!(after.consecutive_failures, before.consecutive_failures);
        assert_eq!(after.pending_changes, before.pending_changes);
        assert!(after.retry_in_ms.is_some());
    }
    assert!(m.shutdown(3000).unwrap());
}

/// A-M4 + A-L4: an offline target is re-checked with backoff whatever is
/// waiting (no 20 ms spin); a mount change wakes it at once; while idle
/// the target is checked rarely.
#[test]
fn an_offline_target_is_rechecked_with_backoff_not_in_a_loop() {
    let t = tempfile::tempdir().unwrap();
    let files = originals(t.path());
    let h = internal_session(t.path(), "S", &files[..1]);
    let (check, checks) = counting(Arc::new(|_p: &Path, _: Option<&VolumeId>| {
        Err("not mounted".into())
    }));
    let m = manager(
        config(&t.path().join("offline"), t.path()),
        check,
        Arc::new(SystemRunner),
        PathBuf::from("/usr/bin/rsync"),
    );
    wait("first check", 5, || checks.load(Ordering::SeqCst) >= 1);
    m.after_import(h.clone(), 1).unwrap();
    m.note_changes(h, 3).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    let n = checks.load(Ordering::SeqCst);
    assert!(n <= 2, "{n} checks in 2 s while offline");
    // A volume was mounted: checked right away.
    m.volumes_changed().unwrap();
    wait("recheck", 2, || checks.load(Ordering::SeqCst) > n);
    assert!(m.shutdown(3000).unwrap());
    // Idle and online: a check every `idle_check`, not every second.
    let (check, checks) = counting(Arc::new(real_check));
    let target = t.path().join("online");
    fs::create_dir(&target).unwrap();
    let m = manager(
        config(&target, t.path()),
        check,
        Arc::new(SystemRunner),
        PathBuf::from("/usr/bin/rsync"),
    );
    std::thread::sleep(Duration::from_secs(2));
    assert!(checks.load(Ordering::SeqCst) <= 1, "{checks:?}");
    assert!(m.shutdown(3000).unwrap());
}

/// A-L1: another run holding the target (another process) is "busy",
/// recorded once, retried after a backoff, then archives.
#[test]
fn a_busy_target_backs_off_and_is_recorded_once() {
    let t = tempfile::tempdir().unwrap();
    let files = originals(t.path());
    let h = internal_session(t.path(), "S", &files[..1]);
    let target = t.path().join("target");
    fs::create_dir_all(&target).unwrap();
    let lock_dir = t.path().join("locks");
    let held = TargetLock::try_acquire(&target, Some(&lock_dir)).unwrap();
    let m = manager(
        config(&target, &lock_dir),
        Arc::new(real_check),
        Arc::new(SystemRunner),
        rsyncs()[0].clone(),
    );
    m.after_import(h, 1).unwrap();
    wait("busy", 10, || runs(&m).iter().any(|r| r.outcome == "busy"));
    m.sync_now().unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    let busy = runs(&m).iter().filter(|r| r.outcome == "busy").count();
    assert_eq!(busy, 1, "{:?}", runs(&m));
    drop(held);
    wait("archived after the backoff", 30, || {
        runs(&m)[0].outcome == "succeeded"
    });
    assert!(m.shutdown(3000).unwrap());
}

/// Final journeys 2 N2: rejected photos (and the session `Trash/`) are archived by
/// default (the archive is the backup); leaving them out is a setting, and the status
/// counts what was left out.
#[test]
#[allow(clippy::too_many_lines)]
fn rejected_photos_are_archived_by_default() {
    use crate::session::{PickFlag, SessionFolder};
    let Some(rsync) = rsyncs().into_iter().next() else {
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let files: Vec<PathBuf> = ["keep.ARW", "rej[1].ARW", "trashed.ARW"]
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let p = t.path().join(n);
            fs::write(&p, vec![i as u8 + 1; 5000 + i]).unwrap();
            p
        })
        .collect();
    let h = internal_session(t.path(), "Cull", &files);
    let ids: Vec<(String, i64)> = block_on(h.clone().variants(CancelToken::new()))
        .unwrap()
        .into_iter()
        .map(|r| (r.file_name, r.variant_id))
        .collect();
    let id = |n: &str| ids.iter().find(|(f, _)| f == n).unwrap().1;
    let reject = vec![id("rej[1].ARW"), id("trashed.ARW")];
    block_on(
        h.clone()
            .set_pick(reject, PickFlag::Rejected, CancelToken::new()),
    )
    .unwrap();
    let moved = block_on(h.clone().move_to_folder(
        vec![id("trashed.ARW")],
        SessionFolder::Trash,
        CancelToken::new(),
    ))
    .unwrap();
    assert_eq!(moved.len(), 1);
    let target = t.path().join("archive");
    fs::create_dir(&target).unwrap();
    let cfg = ArchiveConfig {
        archive_rejected: false,
        ..config(&target, &t.path().join("locks"))
    };
    let m = manager(
        cfg.clone(),
        Arc::new(real_check),
        Arc::new(SystemRunner),
        rsync,
    );
    m.register_session(h.clone()).unwrap();
    m.after_import(h.clone(), 3).unwrap();
    wait("archive run", 120, || !runs(&m).is_empty());
    assert_eq!(runs(&m)[0].outcome, "succeeded", "{:?}", runs(&m));
    let dest = dest_of(&m, &target, "Cull");
    assert!(dest.join("Capture/keep.ARW").is_file());
    assert!(
        !dest.join("Capture/rej[1].ARW").exists(),
        "a rejected photo is not archived"
    );
    assert!(
        !dest.join("Trash").exists(),
        "the session Trash is not archived"
    );
    // N2: the status says so.
    let s = m.status().unwrap().sessions[0].clone();
    assert_eq!((s.originals, s.rejects_excluded), (3, 2), "{s:?}");
    // The defaults: rejects are archived (the archive is the backup).
    m.set_config(config(&target, &t.path().join("locks")))
        .unwrap();
    m.sync_now().unwrap();
    wait("second run", 120, || {
        runs(&m).len() >= 2 && dest.join("Capture/rej[1].ARW").is_file()
    });
    assert!(dest.join("Trash/trashed.ARW").is_file());
    wait("counts", 10, || {
        m.status().unwrap().sessions[0].rejects_excluded == 0
    });
    assert_eq!(m.status().unwrap().sessions[0].originals, 3);
    assert!(m.shutdown(5000).unwrap());
}

/// A fake rsync 3 that always fails with `stderr` (exit 11).
fn failing_rsync(dir: &Path, stderr: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let fake = dir.join("fake-rsync");
    fs::write(
        &fake,
        format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'rsync  version 3.4.1  protocol version 32'; exit 0; fi\n\
             echo '{stderr}' >&2\nexit 11\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    fake
}

fn offline() -> Arc<CheckFn> {
    Arc::new(|p: &Path, _: Option<&VolumeId>| Err(format!("{} is not mounted", p.display())))
}

/// final-journeys2 N1: a failed run, then a relaunch (a new manager) with the
/// target offline: the session still says the last run failed and what is
/// waiting; a later success is what the next launch shows.
#[test]
fn the_last_result_survives_a_relaunch() {
    let t = tempfile::tempdir().unwrap();
    let files = originals(t.path());
    let h = internal_session(t.path(), "S", &files[..2]);
    let target = t.path().join("target");
    fs::create_dir_all(&target).unwrap();
    let cfg = config(&target, t.path());
    let fake = failing_rsync(
        t.path(),
        "rsync: [receiver] write failed on \"/x/S.ARW\": No space left on device (28)",
    );
    let m = manager(
        cfg.clone(),
        Arc::new(real_check),
        Arc::new(SystemRunner),
        fake,
    );
    m.after_import(h.clone(), 2).unwrap();
    wait("failed run", 30, || {
        runs(&m).iter().any(|r| r.outcome == "failed")
    });
    m.note_changes(h.clone(), 3).unwrap();
    assert!(m.shutdown(3000).unwrap());
    drop(m);

    // Relaunch, target offline: nothing runs, but nothing claims "archived".
    let m = manager(
        cfg.clone(),
        offline(),
        Arc::new(SystemRunner),
        PathBuf::from("/usr/bin/rsync"),
    );
    m.register_session(h.clone()).unwrap();
    let s = m.status().unwrap().sessions[0].clone();
    assert!(
        s.last_error
            .as_deref()
            .unwrap()
            .starts_with("The archive disk is full"),
        "{s:?}"
    );
    assert!(
        s.last_error_detail
            .as_deref()
            .unwrap()
            .contains("No space left")
    );
    assert_eq!(s.last_success_ms, None);
    assert_eq!(
        s.pending_changes, 5,
        "2 imported + 3 changed, none archived"
    );
    assert!(m.shutdown(3000).unwrap());
    drop(m);

    // Relaunch with the target back: the catch-up run goes at once (no
    // debounce, no interval) and its success is saved.
    let Some(rsync) = rsyncs().into_iter().next() else {
        return;
    };
    let m = manager(
        ArchiveConfig {
            debounce_secs: 3600,
            ..cfg.clone()
        },
        Arc::new(real_check),
        Arc::new(SystemRunner),
        rsync.clone(),
    );
    m.register_session(h.clone()).unwrap();
    wait("catch-up run", 60, || {
        runs(&m).iter().any(|r| r.outcome == "succeeded")
    });
    let s = m.status().unwrap().sessions[0].clone();
    assert!(s.last_error.is_none() && s.last_error_detail.is_none() && s.pending_changes == 0);
    assert_eq!(s.originals, 2);
    let archived_at = s.last_success_ms.unwrap();
    assert!(m.shutdown(3000).unwrap());
    drop(m);

    let m = manager(cfg.clone(), offline(), Arc::new(SystemRunner), rsync);
    m.register_session(h.clone()).unwrap();
    let s = m.status().unwrap().sessions[0].clone();
    assert_eq!(s.last_success_ms, Some(archived_at));
    assert!(s.last_error.is_none() && s.pending_changes == 0);
    assert!(m.shutdown(3000).unwrap());
    drop(m);
    // Another target knows nothing of this one.
    let store = PathBuf::from(h.root().unwrap());
    let other = SavedState::load(&store, &t.path().join("other").to_string_lossy());
    assert_eq!(other.last_success_ms, None);
    assert!(!other.clean());
    assert!(SavedState::load(&store, &cfg.target).clean());
}

/// Each run says what it sent, and the runs are kept in the session's store: a
/// relaunch still has them for the popover's chart, for this target only.
#[test]
fn run_history_with_its_figures_survives_a_relaunch() {
    let Some(rsync) = rsyncs().into_iter().next() else {
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let files = originals(t.path());
    let h = internal_session(t.path(), "S", &files[..2]);
    let target = t.path().join("target");
    fs::create_dir_all(&target).unwrap();
    let cfg = config(&target, t.path());
    let fake = failing_rsync(t.path(), "rsync: connection unexpectedly closed");
    let m = manager(
        cfg.clone(),
        Arc::new(real_check),
        Arc::new(SystemRunner),
        fake,
    );
    m.after_import(h.clone(), 2).unwrap();
    wait("failed run", 30, || {
        runs(&m).iter().any(|r| r.outcome == "failed")
    });
    assert!(m.shutdown(3000).unwrap());
    drop(m);
    let m = manager(
        cfg.clone(),
        Arc::new(real_check),
        Arc::new(SystemRunner),
        rsync.clone(),
    );
    m.register_session(h.clone()).unwrap();
    wait("catch-up run", 60, || {
        runs(&m).iter().any(|r| r.outcome == "succeeded")
    });
    let ok = runs(&m)[0].clone();
    let sent: u64 = files[..2]
        .iter()
        .map(|f| fs::metadata(f).unwrap().len())
        .sum();
    assert!(ok.bytes_transferred.unwrap() >= sent, "{ok:?}");
    assert!(ok.files_transferred.unwrap() >= 2, "{ok:?}");
    assert!(ok.files_checked.unwrap() >= 2, "{ok:?}");
    let history = m.status().unwrap().history;
    assert_eq!(
        history
            .iter()
            .map(|r| r.outcome.as_str())
            .collect::<Vec<_>>(),
        ["failed", "succeeded"],
        "oldest first, both launches"
    );
    assert_eq!(
        history[0].bytes_transferred, None,
        "a failed run sent nothing known"
    );
    assert_eq!(history[1].bytes_transferred, ok.bytes_transferred);
    assert!(history[0].detail.is_none() && history[1].warnings.is_empty());
    assert!(m.shutdown(3000).unwrap());
    drop(m);

    // Relaunch: no run this launch, the history is still there.
    let m = manager(
        cfg.clone(),
        offline(),
        Arc::new(SystemRunner),
        rsync.clone(),
    );
    m.register_session(h.clone()).unwrap();
    let st = m.status().unwrap();
    assert_eq!(st.runs, []);
    assert_eq!(st.history, history);
    // Another target: its own (empty) history.
    m.set_config(ArchiveConfig {
        target: t.path().join("other").to_string_lossy().into_owned(),
        ..cfg.clone()
    })
    .unwrap();
    assert_eq!(m.status().unwrap().history, []);
    assert!(m.shutdown(3000).unwrap());
    // On disk, in the session's store.
    let store = PathBuf::from(h.root().unwrap());
    assert_eq!(history::load(&store).len(), 2);
}

#[test]
fn errors_are_put_in_words() {
    let rsync = |stderr: &str| ArchiveError::Rsync {
        code: Some(11),
        stderr: stderr.into(),
    };
    let io = |kind: io::ErrorKind| ArchiveError::Io {
        path: "/x".into(),
        source: io::Error::from(kind),
    };
    let none = || None;
    assert_eq!(
        human_error(
            &rsync("write failed: No space left on device (28)"),
            Some(16),
            || Some(1_234_000_000)
        ),
        "The archive disk is full (1.2 GB free) — 16 files not archived."
    );
    assert_eq!(
        human_error(&rsync("No space left on device"), None, none),
        "The archive disk is full."
    );
    assert_eq!(
        human_error(&rsync("No space left on device"), Some(0), none),
        "The archive disk is full.",
        "nothing verifiably missing: no number"
    );
    assert_eq!(
        human_error(&rsync("mkstemp: Permission denied (13)"), Some(1), none),
        "Luxtable isn't allowed to write to the archive folder — 1 file not archived."
    );
    assert_eq!(
        human_error(&io(io::ErrorKind::PermissionDenied), None, none),
        "Luxtable isn't allowed to write to the archive folder."
    );
    assert_eq!(
        human_error(
            &rsync("rsync: connection unexpectedly closed"),
            Some(2),
            none
        ),
        "The connection to the archive was lost — 2 files not archived."
    );
    assert_eq!(
        human_error(&rsync("Read-only file system (30)"), None, none),
        "The archive disk is read-only."
    );
    assert_eq!(
        human_error(&rsync("something odd"), None, none),
        "The archive copy failed."
    );
    assert_eq!(
        human_error(
            &ArchiveError::TargetUnavailable {
                root: "/Volumes/pics".into(),
                reason: "not mounted".into()
            },
            Some(4),
            none
        ),
        "The archive disk is not mounted."
    );
    assert_eq!(
        human_error(&ArchiveError::RsyncNotFound, None, none),
        "No rsync was found on this Mac."
    );
    assert_eq!(
        human_error(
            &ArchiveError::Incomplete {
                problems: vec!["a".into(), "b".into()]
            },
            Some(1),
            none
        ),
        "2 files not archived."
    );
    assert_eq!(
        human_error(&ArchiveError::Cancelled, None, none),
        "Cancelled."
    );
    assert_eq!(
        human_error(
            &ArchiveError::TargetNotUsable {
                root: "/t".into(),
                reason: "it is a file".into()
            },
            None,
            none
        ),
        "The archive folder can't be used: it is a file."
    );
    assert_eq!(human_bytes(512_000), "512 KB");
    assert_eq!(human_bytes(850_000_000), "850 MB");
    assert_eq!(human_bytes(2_500_000_000_000), "2.5 TB");
    assert!(free_space(Path::new("/")).is_some_and(|b| b > 0));
    assert_eq!(free_space(Path::new("/no/such/dir/here")), None);
}

/// N1c: the "not archived" number is what the target verifiably lacks.
#[test]
fn missing_originals_are_counted_on_the_target() {
    let t = tempfile::tempdir().unwrap();
    let (src, dest) = (t.path().join("S"), t.path().join("T"));
    for d in [&src, &dest] {
        fs::create_dir_all(d.join("Capture")).unwrap();
    }
    let originals: Vec<PathBuf> = ["a.ARW", "b.ARW", "c.ARW", "d.ARW"]
        .iter()
        .map(|n| {
            let p = src.join("Capture").join(n);
            fs::write(&p, [1u8; 100]).unwrap();
            p
        })
        .collect();
    fs::write(dest.join("Capture/a.ARW"), [1u8; 100]).unwrap(); // there
    fs::write(dest.join("Capture/b.ARW"), [1u8; 40]).unwrap(); // cut short
    // c and d: absent. Outside the source: not counted.
    let mut all = originals.clone();
    all.push(t.path().join("elsewhere.ARW"));
    let folder = FolderDestination::new(ArchiveTarget::new(t.path()), None);
    let claimed = lt_archive::ClaimedDest {
        dest: dest.clone(),
        folder: "T".into(),
        adopted_legacy: false,
    };
    assert_eq!(folder.missing(&src, &claimed, &all), Some(3));
    assert_eq!(folder.missing(&src, &claimed, &originals[..1]), Some(0));
}

/// App review M8: Move to Selects after an archive run. The archive mirrors the
/// session's current layout: the pick ends up only under `Selects/` on the target
/// (moved there, not re-copied next to the old one), and nothing is deleted.
#[test]
fn move_to_selects_after_an_archive_run_leaves_one_copy() {
    use crate::session::SessionFolder;
    let Some(rsync) = rsyncs().into_iter().next() else {
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let files: Vec<PathBuf> = ["pick.ARW", "other.ARW"]
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let p = t.path().join(n);
            fs::write(&p, vec![i as u8 + 7; 4000 + i]).unwrap();
            p
        })
        .collect();
    let h = internal_session(t.path(), "Move", &files);
    let target = t.path().join("archive");
    fs::create_dir(&target).unwrap();
    let cfg = config(&target, &t.path().join("locks"));
    let m = manager(cfg, Arc::new(real_check), Arc::new(SystemRunner), rsync);
    m.register_session(h.clone()).unwrap();
    m.after_import(h.clone(), 2).unwrap();
    wait("archive run", 120, || !runs(&m).is_empty());
    assert_eq!(runs(&m)[0].outcome, "succeeded", "{:?}", runs(&m));
    let dest = dest_of(&m, &target, "Move");
    assert!(dest.join("Capture/pick.ARW").is_file());
    let ids: Vec<(String, i64)> = block_on(h.clone().variants(CancelToken::new()))
        .unwrap()
        .into_iter()
        .map(|r| (r.file_name, r.variant_id))
        .collect();
    let pick = ids.iter().find(|(f, _)| f == "pick.ARW").unwrap().1;
    let moved = block_on(h.clone().move_to_folder(
        vec![pick],
        SessionFolder::Selects,
        CancelToken::new(),
    ))
    .unwrap();
    assert_eq!(moved.len(), 1);
    m.sync_now().unwrap();
    wait("second run", 120, || {
        runs(&m).len() >= 2 && dest.join("Selects/pick.ARW").is_file()
    });
    assert!(
        runs(&m).iter().all(|r| r.outcome == "succeeded"),
        "{:?}",
        runs(&m)
    );
    assert!(
        !dest.join("Capture/pick.ARW").exists(),
        "no second copy under Capture"
    );
    assert!(dest.join("Capture/other.ARW").is_file());
    assert_eq!(
        fs::read(dest.join("Selects/pick.ARW")).unwrap(),
        fs::read(&files[0]).unwrap()
    );
    assert!(m.shutdown(5000).unwrap());
}

/// A folder opened in place is registered as "not archived" until the user chooses
/// Archive This Folder; registering it again then schedules it.
#[test]
fn a_folder_opened_in_place_joins_the_archive_when_the_user_asks() {
    let t = tempfile::tempdir().unwrap();
    let shoot = t.path().join("shoot");
    fs::create_dir(&shoot).unwrap();
    for f in originals(t.path()).iter().take(2) {
        fs::copy(f, shoot.join(f.file_name().unwrap())).unwrap();
    }
    let probe = Probe {
        volume_ok: |_| Ok(()),
        ..Probe::RAW
    };
    let h =
        Arc::new(open_in_place(&shoot, None, None, &probe, &|| false, &mut |_, _, _| {}).unwrap());
    let target = t.path().join("archive");
    fs::create_dir(&target).unwrap();
    let m = manager(
        config(&target, t.path()),
        Arc::new(real_check),
        Arc::new(SystemRunner),
        PathBuf::from("/usr/bin/rsync"),
    );
    assert!(!m.register_session(h.clone()).unwrap());
    m.sync_now().unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let st = m.status().unwrap();
    assert_eq!(st.runs.len(), 0, "nothing is copied before the user asks");
    let why = st.sessions[0].not_archivable.clone().unwrap();
    assert!(why.contains("Archive This Folder"), "{why}");
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);

    h.archive_this_folder().unwrap();
    assert!(m.register_session(h.clone()).unwrap());
    let st = m.status().unwrap();
    assert_eq!(st.sessions.len(), 1, "one line for the folder, not two");
    assert_eq!(st.sessions[0].not_archivable, None);
    assert!(m.shutdown(5000).unwrap());
}

mod object;
