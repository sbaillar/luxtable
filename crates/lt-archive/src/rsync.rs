//! rsync discovery, argument building, progress parsing, and process running
//! behind a [`CommandRunner`] seam.

use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::ArchiveError;
use crate::archiver::{RunStats, SNAPSHOT_REL};

/// Homebrew rsync 3.x (preferred), then the system openrsync.
pub const DEFAULT_RSYNC_PATHS: &[&str] = &["/opt/homebrew/bin/rsync", "/usr/bin/rsync"];

/// macOS's `admin` group: Homebrew's folders are writable by it, and its members can
/// become root anyway.
const ADMIN_GID: u32 = 80;

/// Whether a file or folder with this owner, group and mode can only be changed by
/// root, by user `me`, or by an administrator.
fn only_ours_to_change(uid: u32, gid: u32, mode: u32, me: u32) -> bool {
    (uid == 0 || uid == me)
        && mode & 0o002 == 0
        && (mode & 0o020 == 0 || gid == 0 || gid == ADMIN_GID)
}

/// Whether `program` is safe to run as this user: the binary (links followed), its
/// folder and the folder that names it belong to root or the user and aren't writable
/// by anyone else. Homebrew's prefix belongs to whoever installed it: on a shared Mac
/// that may be another account, whose `rsync` must not run as this one.
fn trusted_program(program: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let me = rustix::process::geteuid().as_raw();
    let ok = |p: &Path| {
        std::fs::metadata(p).is_ok_and(|m| only_ours_to_change(m.uid(), m.gid(), m.mode(), me))
    };
    let Ok(real) = std::fs::canonicalize(program) else {
        return false;
    };
    [program.parent(), Some(real.as_path()), real.parent()]
        .into_iter()
        .all(|p| p.is_some_and(ok))
}

/// Which rsync implementation we are driving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RsyncFlavor {
    /// Samba rsync ≥ 3 (supports `--info=progress2`).
    Rsync3 { version: String },
    /// Older samba rsync (2.x): no `--info`.
    Legacy { version: String },
    /// Apple's openrsync (macOS 15+ `/usr/bin/rsync`), protocol 29.
    Openrsync,
}

impl RsyncFlavor {
    /// Parse `rsync --version` output.
    pub fn from_version_output(out: &str) -> Self {
        if out.contains("openrsync") {
            return Self::Openrsync;
        }
        let version = out
            .split_whitespace()
            .skip_while(|w| *w != "version")
            .nth(1)
            .unwrap_or_default()
            .to_owned();
        let major: u32 = version
            .split('.')
            .next()
            .and_then(|m| m.parse().ok())
            .unwrap_or(0);
        if major >= 3 {
            Self::Rsync3 { version }
        } else {
            Self::Legacy { version }
        }
    }

    pub fn supports_progress2(&self) -> bool {
        matches!(self, Self::Rsync3 { .. })
    }

    /// Whether the parallel copy can run: a dry run with `--out-format=%i %l %n` and
    /// `--files-from` (rsync 3 and openrsync; rsync 2 is left to the single pass).
    pub fn supports_parallel(&self) -> bool {
        !matches!(self, Self::Legacy { .. })
    }
}

/// A command to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

/// How a command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// Exit code; `None` if killed by a signal (e.g. cancelled).
    pub code: Option<i32>,
    pub stderr: String,
}

/// Runs external processes. Tests use a fake; production uses [`SystemRunner`].
pub trait CommandRunner: Send + Sync {
    /// Run `cmd`, calling `on_line` for every stdout line (split on `\n` *and*
    /// `\r`, since rsync redraws progress with carriage returns). Must kill the
    /// process promptly once `cancel` is set.
    fn run(
        &self,
        cmd: &CommandSpec,
        on_line: &mut dyn FnMut(&str),
        cancel: &AtomicBool,
    ) -> io::Result<CommandOutput>;
}

/// [`CommandRunner`] backed by `std::process`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemRunner;

/// iOS can't start processes, so there is no rsync to run: archiving stays a Mac job.
#[cfg(not(target_os = "macos"))]
impl CommandRunner for SystemRunner {
    fn run(
        &self,
        cmd: &CommandSpec,
        _on_line: &mut dyn FnMut(&str),
        _cancel: &AtomicBool,
    ) -> io::Result<CommandOutput> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "{} can't run here: archiving needs macOS",
                cmd.program.display()
            ),
        ))
    }
}

#[cfg(target_os = "macos")]
impl CommandRunner for SystemRunner {
    fn run(
        &self,
        cmd: &CommandSpec,
        on_line: &mut dyn FnMut(&str),
        cancel: &AtomicBool,
    ) -> io::Result<CommandOutput> {
        let mut child = Command::new(&cmd.program)
            .args(&cmd.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("no stdout"))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("no stderr"))?;
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            let err_reader = s.spawn(move || {
                let mut buf = String::new();
                let _ = stderr.read_to_string(&mut buf);
                buf
            });
            // Watchdog: kill the child when cancelled; reaps it on exit.
            let watchdog = s.spawn(|| -> io::Result<Option<i32>> {
                loop {
                    if let Some(status) = child.try_wait()? {
                        return Ok(status.code());
                    }
                    if cancel.load(Ordering::Relaxed) || done.load(Ordering::Relaxed) {
                        let _ = child.kill();
                        return Ok(child.wait()?.code());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
            let mut pending = Vec::new();
            let mut buf = [0u8; 8192];
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        for &b in &buf[..n] {
                            if b == b'\n' || b == b'\r' {
                                if !pending.is_empty() {
                                    on_line(&String::from_utf8_lossy(&pending));
                                    pending.clear();
                                }
                            } else {
                                pending.push(b);
                            }
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        done.store(true, Ordering::Relaxed);
                        let _ = watchdog.join();
                        return Err(e);
                    }
                }
            }
            if !pending.is_empty() {
                on_line(&String::from_utf8_lossy(&pending));
            }
            let code = watchdog
                .join()
                .map_err(|_| io::Error::other("watchdog panicked"))??;
            let stderr = err_reader.join().unwrap_or_default();
            Ok(CommandOutput { code, stderr })
        })
    }
}

/// One `--info=progress2` line, e.g.
/// `  1,238,099  45%  115.13MB/s  0:00:10 (xfr#5, to-chk=10/20)`.
#[derive(Debug, Clone, PartialEq)]
pub struct RsyncProgress {
    pub bytes: u64,
    pub percent: u8,
    pub bytes_per_sec: f64,
    pub eta: Option<Duration>,
    pub files_transferred: Option<u64>,
    /// (remaining to check, total) from `to-chk=`/`ir-chk=`.
    pub to_check: Option<(u64, u64)>,
}

/// Parse a progress line; `None` for anything else (file names, stats).
pub fn parse_progress(line: &str) -> Option<RsyncProgress> {
    let mut words = line.split_whitespace();
    let bytes: u64 = words.next()?.replace(',', "").parse().ok()?;
    let percent: u8 = words.next()?.strip_suffix('%')?.parse().ok()?;
    let bytes_per_sec = parse_rate(words.next()?)?;
    let eta = words.next().and_then(parse_hms);
    let rest: String = words.collect::<Vec<_>>().join(" ");
    let files_transferred = rest
        .split("xfr#")
        .nth(1)
        .and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse().ok());
    let to_check = rest.split("-chk=").nth(1).and_then(|s| {
        let s = s.trim_end_matches(')');
        let (a, b) = s.split_once('/')?;
        Some((a.parse().ok()?, b.parse().ok()?))
    });
    Some(RsyncProgress {
        bytes,
        percent,
        bytes_per_sec,
        eta,
        files_transferred,
        to_check,
    })
}

fn parse_rate(s: &str) -> Option<f64> {
    let s = s.strip_suffix("/s")?;
    let (num, mult) = [("GB", 1e9_f64), ("MB", 1e6), ("kB", 1e3), ("B", 1.0)]
        .iter()
        .find_map(|(suf, m)| s.strip_suffix(suf).map(|n| (n, *m)))?;
    Some(num.replace(',', "").parse::<f64>().ok()? * mult)
}

fn parse_hms(s: &str) -> Option<Duration> {
    let mut secs = 0u64;
    for part in s.split(':') {
        secs = secs * 60 + part.parse::<u64>().ok()?;
    }
    Some(Duration::from_secs(secs))
}

/// Take what one line of rsync's `--stats` summary says into `stats`; any other
/// line is ignored. Understands rsync 3 (`Number of regular files transferred: 2`,
/// `Total transferred file size: 305,000 bytes`, `Number of files: 4 (reg: 2, dir: 2)`),
/// rsync 2 (`Number of files transferred: 2`) and openrsync (`… 305000 B`).
pub fn parse_stats_line(line: &str, stats: &mut RunStats) {
    let Some((key, value)) = line.trim().split_once(": ") else {
        return;
    };
    let number =
        |s: &str| -> Option<u64> { s.split_whitespace().next()?.replace(',', "").parse().ok() };
    match key {
        "Number of regular files transferred" | "Number of files transferred" => {
            stats.files_transferred = number(value);
        }
        "Total transferred file size" => stats.bytes_transferred = number(value),
        "Number of files" => {
            // rsync 3 splits it: `4 (reg: 2, dir: 2)`; the regular files are what count.
            let reg = value.split_once("reg: ").and_then(|(_, r)| number(r));
            stats.files_checked = reg.or_else(|| number(value));
        }
        _ => {}
    }
}

/// Result of one rsync invocation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncResult {
    /// Non-fatal notes (e.g. exit 24: files vanished during transfer).
    pub warnings: Vec<String>,
    /// Source files rsync could not read (exit 23 on the sending side), one
    /// `"<path relative to the source>: <reason>"` each. They are **not** in
    /// the archive: the run is incomplete, not a success.
    pub skipped: Vec<String>,
    /// What the passes sent, from their `--stats` summaries.
    pub stats: RunStats,
}

/// A detected rsync binary plus a runner to execute it.
#[derive(Clone)]
pub struct RsyncRunner {
    runner: Arc<dyn CommandRunner>,
    program: PathBuf,
    flavor: RsyncFlavor,
    modify_window: u32,
    streams: usize,
}

impl std::fmt::Debug for RsyncRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RsyncRunner")
            .field("program", &self.program)
            .field("flavor", &self.flavor)
            .field("modify_window", &self.modify_window)
            .field("streams", &self.streams)
            .finish_non_exhaustive()
    }
}

impl RsyncRunner {
    /// Pick the first existing binary of [`DEFAULT_RSYNC_PATHS`] that is safe to run
    /// (see [`Self::detect_from`]) and probe its version.
    pub fn detect(runner: Arc<dyn CommandRunner>) -> Result<Self, ArchiveError> {
        let paths: Vec<PathBuf> = DEFAULT_RSYNC_PATHS.iter().map(PathBuf::from).collect();
        Self::detect_from(runner, &paths)
    }

    /// The first of `candidates` that exists and that only root, the user or an
    /// administrator can change (the binary and its folder): anything else is skipped,
    /// so the system rsync is used instead of one another account could have replaced.
    pub fn detect_from(
        runner: Arc<dyn CommandRunner>,
        candidates: &[PathBuf],
    ) -> Result<Self, ArchiveError> {
        let program = candidates
            .iter()
            .filter(|p| p.is_file())
            .find(|p| {
                let trusted = trusted_program(p);
                if !trusted {
                    tracing::warn!(
                        program = %p.display(),
                        "rsync skipped: it or its folder can be changed by another account"
                    );
                }
                trusted
            })
            .cloned()
            .ok_or(ArchiveError::RsyncNotFound)?;
        let mut out = String::new();
        let spec = CommandSpec {
            program: program.clone(),
            args: vec!["--version".into()],
        };
        let res = runner
            .run(
                &spec,
                &mut |l| {
                    out.push_str(l);
                    out.push('\n');
                },
                &AtomicBool::new(false),
            )
            .map_err(|e| ArchiveError::Io {
                path: program.clone(),
                source: e,
            })?;
        // openrsync prints its version on stdout, some builds on stderr.
        out.push_str(&res.stderr);
        let flavor = RsyncFlavor::from_version_output(&out);
        if matches!(flavor, RsyncFlavor::Openrsync) {
            tracing::warn!(
                "using openrsync: no --info=progress2; install Homebrew rsync 3.x for progress"
            );
        }
        Ok(Self {
            runner,
            program,
            flavor,
            modify_window: 0,
            streams: PARALLEL_STREAMS,
        })
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    pub fn flavor(&self) -> &RsyncFlavor {
        &self.flavor
    }

    /// Arguments for the main archive pass of `src` into `dest`.
    ///
    /// * `-rlt --no-owner --no-group` instead of `-a`: recurse, symlinks,
    ///   mtimes, but no owner/group/perms/devices. The NAS (NFS, root-squashed
    ///   or mapped to one user) rejects chown/chgrp, which made every run exit
    ///   23 with noise; photo permissions carry no meaning in the archive.
    /// * `--partial-dir=.lt-rsync-partial`: an interrupted transfer leaves its
    ///   partial file in that directory, never under the real name, so a
    ///   truncated ARW can never replace a good archived one.
    /// * `--backup --backup-dir=…`: replaced files are kept. Never `--delete`.
    /// * `--timeout=60`: a hung NAS fails the run instead of blocking forever
    ///   (the checksum pass gets [`CHECKSUM_TIMEOUT_SECS`]: hashing a big `.lt/` goes
    ///   quiet on the socket for a while).
    /// * The index snapshot is left to [`Self::snapshot_pass_args`]: it is rewritten
    ///   every run and must not pile its old copies into the backup dir.
    /// * `--modify-window=N` when the target needs it (FAT: 1 s, see
    ///   [`crate::target::mtime_window_for`]). Never `-1`: nanosecond compares
    ///   re-send (and trash) every file on targets with coarser timestamps.
    ///   Same-second sidecar edits are caught by the checksum pass instead.
    /// * rsync 3 only: `--info=progress2`.
    /// * `--stats` (every pass, every flavour, openrsync too): the summary at the end
    ///   says what was sent, for the run history ([`parse_stats_line`]).
    /// * `--safe-links` (every pass): a link that points outside the session (an
    ///   absolute one, or one that climbs out with `..`) is left out. The session
    ///   folder can come from someone else, and such a link would otherwise sit in
    ///   the archive pointing at whatever is at that path there.
    /// * `--` before the paths (every pass), so a path is never read as an option.
    pub fn args(
        &self,
        src: &Path,
        dest: &Path,
        exclude_from: Option<&Path>,
        backup_dir: &str,
    ) -> Vec<OsString> {
        let mut a = self.common_args(exclude_from, backup_dir, TIMEOUT_SECS);
        if self.flavor.supports_progress2() {
            a.push("--info=progress2".into());
        }
        a.push("--".into());
        a.push(with_trailing_slash(src));
        a.push(with_trailing_slash(dest));
        a
    }

    /// Second pass, on every rsync: `--checksum` over the small, frequently
    /// edited files (sidecars and `.lt/` state, never `.lt/cache/`), so an
    /// edit within the same second (same size) still lands, whatever the
    /// mtime resolution of either side. Unchanged files match by content and
    /// are not re-sent.
    pub fn checksum_pass_args(
        &self,
        src: &Path,
        dest: &Path,
        exclude_from: Option<&Path>,
        backup_dir: &str,
    ) -> Vec<OsString> {
        let mut a = self.common_args(exclude_from, backup_dir, CHECKSUM_TIMEOUT_SECS);
        a.push("--checksum".into());
        for inc in ["*/", "*.json", "*.xmp", "*.XMP", ".lt/**"] {
            a.push(format!("--include={inc}").into());
        }
        a.push("--exclude=*".into());
        a.push("--".into());
        a.push(with_trailing_slash(src));
        a.push(with_trailing_slash(dest));
        a
    }

    /// Third pass: only the session DB snapshot, **without** `--backup`. It is a
    /// derived copy rewritten every run (hundreds of MB on a big library), so its
    /// previous version is simply replaced instead of being kept in the trash.
    /// `exclude_from` still applies first, so a failed snapshot stays excluded.
    pub fn snapshot_pass_args(
        &self,
        src: &Path,
        dest: &Path,
        exclude_from: Option<&Path>,
    ) -> Vec<OsString> {
        let mut a: Vec<OsString> = vec![
            "-rlt".into(),
            "--safe-links".into(),
            "--no-owner".into(),
            "--no-group".into(),
            "--stats".into(),
            format!("--timeout={TIMEOUT_SECS}").into(),
            format!("--partial-dir={PARTIAL_DIR}").into(),
        ];
        if self.modify_window > 0 {
            a.push(format!("--modify-window={}", self.modify_window).into());
        }
        if let Some(f) = exclude_from {
            let mut arg = OsString::from("--exclude-from=");
            arg.push(f);
            a.push(arg);
        }
        for p in ["--include=/.lt/", &format!("--include=/{SNAPSHOT_REL}")] {
            a.push(p.into());
        }
        a.push("--exclude=*".into());
        a.push("--".into());
        a.push(with_trailing_slash(src));
        a.push(with_trailing_slash(dest));
        a
    }

    /// The same runner, with `--modify-window=secs` on every pass (0 = off).
    #[must_use]
    pub fn with_modify_window(mut self, secs: u32) -> Self {
        self.modify_window = secs;
        self
    }

    /// The same runner, copying new and changed originals in `n` parallel streams
    /// before the main pass (`0` and `1` = the main pass alone). Default
    /// [`PARALLEL_STREAMS`].
    #[must_use]
    pub fn with_streams(mut self, n: usize) -> Self {
        self.streams = n;
        self
    }

    /// The dry run that lists what the main pass would send: the main pass's own
    /// arguments (same excludes, same quick check) with `-n`, and one
    /// `<itemized change> <size> <path>` line per entry.
    pub fn list_args(
        &self,
        src: &Path,
        dest: &Path,
        exclude_from: Option<&Path>,
        backup_dir: &str,
    ) -> Vec<OsString> {
        let mut a = self.common_args(exclude_from, backup_dir, TIMEOUT_SECS);
        a.push("--dry-run".into());
        a.push("--out-format=%i %l %n".into());
        a.push("--".into());
        a.push(with_trailing_slash(src));
        a.push(with_trailing_slash(dest));
        a
    }

    /// One parallel stream: the main pass's arguments (the same `--partial-dir`,
    /// `--backup --backup-dir`, `--safe-links`, excludes, never `--delete`), limited
    /// to the files named in `files_from` (paths relative to `src`).
    pub fn stream_args(
        &self,
        src: &Path,
        dest: &Path,
        exclude_from: Option<&Path>,
        backup_dir: &str,
        files_from: &Path,
    ) -> Vec<OsString> {
        let mut a = self.common_args(exclude_from, backup_dir, TIMEOUT_SECS);
        let mut arg = OsString::from("--files-from=");
        arg.push(files_from);
        a.push(arg);
        if self.flavor.supports_progress2() {
            a.push("--info=progress2".into());
        }
        a.push("--".into());
        a.push(with_trailing_slash(src));
        a.push(with_trailing_slash(dest));
        a
    }

    fn common_args(
        &self,
        exclude_from: Option<&Path>,
        backup_dir: &str,
        timeout_secs: u32,
    ) -> Vec<OsString> {
        let mut a: Vec<OsString> = vec![
            "-rlt".into(),
            "--safe-links".into(),
            "--no-owner".into(),
            "--no-group".into(),
            "--stats".into(),
            format!("--timeout={timeout_secs}").into(),
            format!("--partial-dir={PARTIAL_DIR}").into(),
            "--backup".into(),
            format!("--backup-dir={backup_dir}").into(),
            "--exclude=.lt/cache/".into(),
            format!("--exclude=/{SNAPSHOT_REL}").into(),
            "--exclude=*.partial".into(),
            format!("--exclude={PARTIAL_DIR}/").into(),
            format!("--exclude={LEGACY_PARTIAL_DIR}/").into(),
        ];
        if self.modify_window > 0 {
            a.push(format!("--modify-window={}", self.modify_window).into());
        }
        if let Some(f) = exclude_from {
            let mut arg = OsString::from("--exclude-from=");
            arg.push(f);
            a.push(arg);
        }
        debug_assert!(!a.iter().any(|x| x.to_string_lossy().starts_with("--del")));
        a
    }

    /// Run the archive: new and changed originals in parallel streams first (see
    /// [`Self::with_streams`]), then the main, checksum and snapshot passes.
    ///
    /// Exit 0 is success. Exit 24 (files vanished during the transfer) is a
    /// warning. Exit 23 when every error is on the sending side (unreadable
    /// source file) lists those files in [`SyncResult::skipped`]: the rest was
    /// archived, but the run is incomplete. Anything touching the destination
    /// is [`ArchiveError::Rsync`].
    pub fn sync(
        &self,
        src: &Path,
        dest: &Path,
        excludes: &[String],
        backup_dir: &str,
        progress: &mut dyn FnMut(&RsyncProgress),
        cancel: &AtomicBool,
    ) -> Result<SyncResult, ArchiveError> {
        // The patterns go in a file (`--exclude-from`), one per line: thousands of
        // rejected originals must not grow the command line toward `ARG_MAX`.
        let file = exclude_file(excludes).map_err(|e| ArchiveError::Io {
            path: std::env::temp_dir(),
            source: e,
        })?;
        let from = file.as_ref().map(tempfile::NamedTempFile::path);
        let mut result = SyncResult::default();
        // The streams start together: with no destination folder yet, each would
        // try to create it and all but one fail ("File exists").
        if self.streams > 1 && self.flavor.supports_parallel() && dest.is_dir() {
            result = self.parallel_copy(src, dest, from, backup_dir, progress, cancel)?;
        }
        let passes = [
            self.args(src, dest, from, backup_dir),
            self.checksum_pass_args(src, dest, from, backup_dir),
            self.snapshot_pass_args(src, dest, from),
        ];
        for args in passes {
            let spec = CommandSpec {
                program: self.program.clone(),
                args,
            };
            let mut stats = RunStats::default();
            let out = self
                .runner
                .run(
                    &spec,
                    &mut |line| {
                        if let Some(p) = parse_progress(line) {
                            progress(&p);
                        } else {
                            parse_stats_line(line, &mut stats);
                        }
                    },
                    cancel,
                )
                .map_err(|e| ArchiveError::Io {
                    path: self.program.clone(),
                    source: e,
                })?;
            if cancel.load(Ordering::Relaxed) {
                return Err(ArchiveError::Cancelled);
            }
            let r = classify_exit(out.code, &out.stderr, src)?;
            result.stats = result.stats.then(stats);
            for w in r.warnings {
                if !result.warnings.contains(&w) {
                    result.warnings.push(w);
                }
            }
            for f in r.skipped {
                if !result.skipped.contains(&f) {
                    result.skipped.push(f);
                }
            }
        }
        Ok(result)
    }

    /// Copy the new and changed originals in [`Self::with_streams`] parallel rsyncs,
    /// each given its share of what a dry run of the main pass lists. Only originals
    /// (not sidecars or `.lt/` state, which the later passes handle) and only when
    /// there are at least [`MIN_PARALLEL_FILES`] of them; otherwise nothing runs.
    ///
    /// The main pass that follows sends whatever this missed and reports what
    /// couldn't be read, so source-side trouble here (a file gone since the dry run,
    /// an unreadable one) is left to it. Anything touching the destination fails
    /// the run as the main pass would, and stops the other streams. A dry run that
    /// fails falls back to the main pass alone.
    fn parallel_copy(
        &self,
        src: &Path,
        dest: &Path,
        exclude_from: Option<&Path>,
        backup_dir: &str,
        progress: &mut dyn FnMut(&RsyncProgress),
        cancel: &AtomicBool,
    ) -> Result<SyncResult, ArchiveError> {
        let io_err = |e| ArchiveError::Io {
            path: self.program.clone(),
            source: e,
        };
        let spec = CommandSpec {
            program: self.program.clone(),
            args: self.list_args(src, dest, exclude_from, backup_dir),
        };
        let mut files = Vec::new();
        let listed = self.runner.run(
            &spec,
            &mut |line| files.extend(parse_listed(line).filter(|(_, p)| is_original(p))),
            cancel,
        );
        if cancel.load(Ordering::Relaxed) {
            return Err(ArchiveError::Cancelled);
        }
        match listed {
            Ok(out) if matches!(out.code, Some(0 | 23 | 24)) => {}
            other => {
                tracing::warn!(?other, "archive: dry run failed; one rsync pass instead");
                return Ok(SyncResult::default());
            }
        }
        if files.len() < MIN_PARALLEL_FILES.max(self.streams) {
            return Ok(SyncResult::default());
        }
        let total: u64 = files.iter().map(|(size, _)| size).sum();
        let lists = split_by_size(files, self.streams)
            .iter()
            .map(|names| files_from(names))
            .collect::<io::Result<Vec<_>>>()
            .map_err(|e| ArchiveError::Io {
                path: std::env::temp_dir(),
                source: e,
            })?;
        let specs: Vec<CommandSpec> = lists
            .iter()
            .map(|list| CommandSpec {
                program: self.program.clone(),
                args: self.stream_args(src, dest, exclude_from, backup_dir, list.path()),
            })
            .collect();
        let outs = self.run_streams(&specs, src, total, progress, cancel);
        if cancel.load(Ordering::Relaxed) {
            return Err(ArchiveError::Cancelled);
        }
        let mut result = SyncResult::default();
        let mut first_err = None;
        for out in outs {
            let (out, stats) = out.map_err(io_err)?;
            match classify_exit(out.code, &out.stderr, src) {
                Ok(r) => {
                    // Checked counts come from the main pass, which sees everything.
                    result.stats = result.stats.then(RunStats {
                        files_checked: None,
                        ..stats
                    });
                    if !r.skipped.is_empty() {
                        tracing::info!(skipped = ?r.skipped, "archive: left to the main pass");
                    }
                    for w in r.warnings {
                        if !result.warnings.contains(&w) {
                            result.warnings.push(w);
                        }
                    }
                }
                // A stream that another one's failure stopped (killed: no exit code)
                // says less than the failure itself.
                Err(e) => {
                    let killed = out.code.is_none();
                    if first_err.as_ref().is_none_or(|(k, _)| *k && !killed) {
                        first_err = Some((killed, e));
                    }
                }
            }
        }
        first_err.map_or(Ok(result), |(_, e)| Err(e))
    }

    /// Run `specs` at once. Their progress is added up into one figure for
    /// `progress` (on this thread); `cancel`, or a stream that fails, stops them all.
    fn run_streams(
        &self,
        specs: &[CommandSpec],
        src: &Path,
        total: u64,
        progress: &mut dyn FnMut(&RsyncProgress),
        cancel: &AtomicBool,
    ) -> Vec<io::Result<(CommandOutput, RunStats)>> {
        let stop = AtomicBool::new(false);
        let (tx, rx) = std::sync::mpsc::channel::<(usize, RsyncProgress)>();
        std::thread::scope(|s| {
            let handles: Vec<_> = specs
                .iter()
                .enumerate()
                .map(|(k, spec)| {
                    let (tx, stop) = (tx.clone(), &stop);
                    s.spawn(move || {
                        let mut stats = RunStats::default();
                        let out = self.runner.run(
                            spec,
                            &mut |line| {
                                if let Some(p) = parse_progress(line) {
                                    let _ = tx.send((k, p));
                                } else {
                                    parse_stats_line(line, &mut stats);
                                }
                            },
                            stop,
                        );
                        let failed = out
                            .as_ref()
                            .map_or(true, |o| classify_exit(o.code, &o.stderr, src).is_err());
                        if failed {
                            stop.store(true, Ordering::Relaxed);
                        }
                        out.map(|o| (o, stats))
                    })
                })
                .collect();
            drop(tx);
            let mut each = vec![StreamProgress::default(); specs.len()];
            loop {
                match rx.recv_timeout(Duration::from_millis(50)) {
                    Ok((k, p)) => {
                        each[k] = StreamProgress {
                            bytes: p.bytes,
                            bytes_per_sec: p.bytes_per_sec,
                            files: p.files_transferred.unwrap_or(0),
                        };
                        progress(&add_up_progress(&each, total));
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
                if cancel.load(Ordering::Relaxed) {
                    stop.store(true, Ordering::Relaxed);
                }
            }
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(io::Error::other("rsync stream panicked")))
                })
                .collect()
        })
    }
}

/// Copy new and changed originals in this many rsyncs at once. Measured to an NFS
/// share on a NAS over 10 Gb Ethernet (`docs/BENCHMARKS.md`, "Archive"; 200 ARWs,
/// median of 3): a full copy went from 267 to 508 MB/s with rsync 3 and from 171 to
/// 448 MB/s with openrsync; 8 streams were no faster than 4 and had the slowest
/// outliers.
pub const PARALLEL_STREAMS: usize = 4;

/// Fewer originals to send than this: the main pass alone (the dry run that lists
/// them has cost a scan already; a handful of files gains nothing from splitting).
pub const MIN_PARALLEL_FILES: usize = 8;

/// One stream's latest `--info=progress2` figures.
#[derive(Debug, Clone, Copy, Default)]
struct StreamProgress {
    bytes: u64,
    bytes_per_sec: f64,
    files: u64,
}

/// The streams' progress as one: bytes, rates and files add up; percent and ETA
/// are of `total`, the size of everything the streams were given.
fn add_up_progress(each: &[StreamProgress], total: u64) -> RsyncProgress {
    let bytes: u64 = each.iter().map(|p| p.bytes).sum();
    let rate: f64 = each.iter().map(|p| p.bytes_per_sec).sum();
    let percent = if total == 0 {
        100
    } else {
        u8::try_from((u128::from(bytes) * 100 / u128::from(total)).min(100)).unwrap_or(100)
    };
    #[allow(clippy::cast_precision_loss)]
    let eta =
        (rate > 0.0).then(|| Duration::from_secs_f64(total.saturating_sub(bytes) as f64 / rate));
    RsyncProgress {
        bytes,
        percent,
        bytes_per_sec: rate,
        eta,
        files_transferred: Some(each.iter().map(|p| p.files).sum()),
        to_check: None,
    }
}

/// A file the dry run would send, from its `--out-format=%i %l %n` line
/// (`>f+++++++++ 49960448 Capture/DSC1.ARW`): its size and path. `None` for
/// anything else (folders, links, stats), for names rsync escaped (`\#012` for a
/// control character, or a non-ASCII byte outside a UTF-8 locale) and for names a
/// `--files-from` line can't carry as they are (leading or trailing white space, a
/// leading `#` or `;`): those are left to the main pass.
fn parse_listed(line: &str) -> Option<(u64, String)> {
    let (item, rest) = line.split_once(' ')?;
    if !item.starts_with(">f") {
        return None;
    }
    let (size, name) = rest.trim_start().split_once(' ')?;
    let size = size.replace(',', "").parse().ok()?;
    let plain = !name.is_empty()
        && !name.contains('\\')
        && name.trim() == name
        && !name.starts_with(['#', ';']);
    plain.then(|| (size, name.to_owned()))
}

/// Whether `path` (relative to the session) is an original or another big file for
/// the parallel copy: not in a `.lt` folder and not a sidecar.
fn is_original(path: &str) -> bool {
    let sidecar = Path::new(path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("json") || e.eq_ignore_ascii_case("xmp"));
    !sidecar && !path.split('/').any(|c| c == ".lt")
}

/// `files` in `n` lists of about the same total size: biggest first, each to the
/// lightest list so far. No list is empty when there are at least `n` files.
fn split_by_size(mut files: Vec<(u64, String)>, n: usize) -> Vec<Vec<String>> {
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut lists: Vec<(u64, Vec<String>)> = vec![(0, Vec::new()); n.clamp(1, files.len().max(1))];
    for (size, name) in files {
        let lightest = lists
            .iter_mut()
            .min_by_key(|(load, names)| (*load, names.len()))
            .expect("at least one list");
        lightest.0 += size;
        lightest.1.push(name);
    }
    lists.into_iter().map(|(_, names)| names).collect()
}

/// `names` written to a temporary `--files-from` file, one per line.
fn files_from(names: &[String]) -> io::Result<tempfile::NamedTempFile> {
    use std::io::Write;
    let mut f = tempfile::Builder::new()
        .prefix("lt-archive-files-")
        .suffix(".txt")
        .tempfile()?;
    for n in names {
        writeln!(f, "{n}")?;
    }
    f.flush()?;
    Ok(f)
}

/// `excludes` written to a temporary `--exclude-from` file (None when empty). A
/// pattern with a line break can't be written to it: it is dropped (with a warning),
/// which can only archive a file that would have been excluded, never lose one.
fn exclude_file(excludes: &[String]) -> std::io::Result<Option<tempfile::NamedTempFile>> {
    use std::io::Write;
    if excludes.is_empty() {
        return Ok(None);
    }
    let mut f = tempfile::Builder::new()
        .prefix("lt-archive-excludes-")
        .suffix(".txt")
        .tempfile()?;
    for e in excludes {
        if e.contains(['\n', '\r']) {
            tracing::warn!(pattern = %e.escape_debug(), "exclude pattern with a line break dropped");
            continue;
        }
        writeln!(f, "{e}")?;
    }
    f.flush()?;
    Ok(Some(f))
}

/// rsync `--timeout` for the main pass and the snapshot pass.
const TIMEOUT_SECS: u32 = 60;
/// `--timeout` for the `--checksum` pass, which hashes every sidecar and `.lt/` file on
/// both ends before sending anything.
const CHECKSUM_TIMEOUT_SECS: u32 = 600;

/// Directory (relative to the destination) holding interrupted transfers.
pub const PARTIAL_DIR: &str = ".lt-rsync-partial";

/// Migration source: version 0.1's partial-transfer folder. Interrupted runs may
/// have left it on the target; it is skipped, never removed.
pub const LEGACY_PARTIAL_DIR: &str = ".ds-rsync-partial";

/// Map an rsync exit to warnings, skipped files or an error (see [`RsyncRunner::sync`]).
fn classify_exit(code: Option<i32>, stderr: &str, src: &Path) -> Result<SyncResult, ArchiveError> {
    match code {
        Some(0) => Ok(SyncResult::default()),
        Some(24) => Ok(SyncResult {
            warnings: vec![format!(
                "some source files vanished during transfer: {}",
                tail(stderr)
            )],
            ..SyncResult::default()
        }),
        Some(23) if only_source_side_errors(stderr, src) => {
            let mut skipped = parse_source_errors(stderr, src);
            if skipped.is_empty() {
                skipped.push(format!(
                    "some source files could not be read: {}",
                    tail(stderr)
                ));
            }
            Ok(SyncResult {
                skipped,
                ..SyncResult::default()
            })
        }
        code => Err(ArchiveError::Rsync {
            code,
            stderr: tail(stderr),
        }),
    }
}

/// One `"<path relative to src>: <reason>"` per unreadable source file named
/// in rsync's stderr. Understands rsync 3 (`rsync: [sender] send_files failed
/// to open "/src/a.ARW": Permission denied (13)`) and openrsync
/// (`rsync(123): error: /src/a.ARW: open (2) in /x: Permission denied`).
/// Vanished files and summary lines are not listed.
pub fn parse_source_errors(stderr: &str, src: &Path) -> Vec<String> {
    let src = src.to_string_lossy();
    let src = src.trim_end_matches('/');
    let rel = |p: &str| -> String {
        p.strip_prefix(src)
            .map_or(p, |r| r.trim_start_matches('/'))
            .to_owned()
    };
    let mut out: Vec<String> = Vec::new();
    for line in stderr.lines().map(str::trim) {
        if line.is_empty()
            || line.contains("some files/attrs were not transferred")
            || line.contains("some files vanished")
            || line.contains("file has vanished")
            || line.starts_with("rsync error:")
        {
            continue;
        }
        let entry = if let Some(start) = line.find('"') {
            // rsync 3: the path is quoted, the reason follows `": `.
            let rest = &line[start + 1..];
            let Some(end) = rest.find('"') else { continue };
            let path = &rest[..end];
            let reason = rest[end + 1..]
                .trim_start_matches(':')
                .trim()
                .trim_start_matches("failed:")
                .trim();
            let reason = if reason.is_empty() {
                "unreadable"
            } else {
                reason
            };
            format!("{}: {reason}", rel(path))
        } else if let Some(start) = line.find(src).filter(|_| !src.is_empty()) {
            // openrsync: `…: /src/path: op (errno) in …: reason`.
            let rest = &line[start..];
            let path = rest.split(": ").next().unwrap_or(rest);
            let reason = rest.rsplit(": ").next().unwrap_or("unreadable");
            format!("{}: {reason}", rel(path))
        } else {
            continue;
        };
        if !out.contains(&entry) {
            out.push(entry);
        }
    }
    out
}

/// True when every error line blames the sending side: rsync 3 tags them
/// `[sender]`; openrsync names the source path. Summary lines are ignored.
fn only_source_side_errors(stderr: &str, src: &Path) -> bool {
    let src = src.to_string_lossy();
    let src = src.trim_end_matches('/');
    let mut errors = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter(|l| {
            !l.contains("some files/attrs were not transferred")
                && !l.contains("some files vanished")
        })
        .peekable();
    errors.peek().is_some()
        && errors.all(|l| {
            !l.contains("[receiver]")
                && !l.contains("[generator]")
                && (l.contains("[sender]") || l.contains("file has vanished") || l.contains(src))
        })
}

fn with_trailing_slash(p: &Path) -> OsString {
    let mut s = p.as_os_str().to_owned();
    if !s.to_string_lossy().ends_with('/') {
        s.push("/");
    }
    s
}

/// Last few lines of stderr, for error messages.
fn tail(s: &str) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(5)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Fake runner: records commands, replays scripted stdout + exit code.
    pub(crate) struct FakeRunner {
        pub calls: Mutex<Vec<CommandSpec>>,
        pub version: String,
        pub lines: Vec<String>,
        pub code: Option<i32>,
        pub stderr: String,
        pub io_error: bool,
    }

    impl FakeRunner {
        pub fn new(version: &str) -> Self {
            Self {
                calls: Mutex::default(),
                version: version.into(),
                lines: vec![],
                code: Some(0),
                stderr: String::new(),
                io_error: false,
            }
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(
            &self,
            cmd: &CommandSpec,
            on_line: &mut dyn FnMut(&str),
            _: &AtomicBool,
        ) -> io::Result<CommandOutput> {
            self.calls.lock().unwrap().push(cmd.clone());
            if cmd.args == ["--version"] {
                on_line(&self.version);
                return Ok(CommandOutput {
                    code: Some(0),
                    stderr: String::new(),
                });
            }
            if self.io_error {
                return Err(io::Error::other("spawn failed"));
            }
            for l in &self.lines {
                on_line(l);
            }
            Ok(CommandOutput {
                code: self.code,
                stderr: self.stderr.clone(),
            })
        }
    }

    fn exe(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, b"").unwrap();
        p
    }

    #[test]
    fn flavor_detection() {
        assert_eq!(
            RsyncFlavor::from_version_output(
                "openrsync: protocol version 29\nrsync version 2.6.9 compatible"
            ),
            RsyncFlavor::Openrsync
        );
        let v3 = RsyncFlavor::from_version_output(
            "rsync  version 3.4.1  protocol version 32\nCopyright",
        );
        assert_eq!(
            v3,
            RsyncFlavor::Rsync3 {
                version: "3.4.1".into()
            }
        );
        assert!(v3.supports_progress2());
        let old = RsyncFlavor::from_version_output("rsync  version 2.6.9  protocol version 29");
        assert_eq!(
            old,
            RsyncFlavor::Legacy {
                version: "2.6.9".into()
            }
        );
        assert!(!old.supports_progress2());
        assert_eq!(
            RsyncFlavor::from_version_output("garbage"),
            RsyncFlavor::Legacy {
                version: String::new()
            }
        );
    }

    #[test]
    fn detect_prefers_first_existing_candidate() {
        let t = tempfile::tempdir().unwrap();
        let brew = t.path().join("brew-rsync");
        let sys = exe(t.path(), "sys-rsync");
        let fake = Arc::new(FakeRunner::new("openrsync: protocol version 29"));
        let r = RsyncRunner::detect_from(fake.clone(), &[brew.clone(), sys.clone()]).unwrap();
        assert_eq!(r.program(), sys);
        assert_eq!(r.flavor(), &RsyncFlavor::Openrsync);
        exe(t.path(), "brew-rsync");
        let fake = Arc::new(FakeRunner::new("rsync  version 3.4.1  protocol version 32"));
        let r = RsyncRunner::detect_from(fake, &[brew.clone(), sys]).unwrap();
        assert_eq!(r.program(), brew);
        assert!(format!("{r:?}").contains("Rsync3"));
        assert!(matches!(
            RsyncRunner::detect_from(Arc::new(FakeRunner::new("")), &[]),
            Err(ArchiveError::RsyncNotFound)
        ));
    }

    /// Homebrew's prefix belongs to whoever installed it: an rsync that another
    /// account (or anyone) can replace is passed over for the next candidate.
    #[test]
    fn detect_skips_a_binary_others_can_change() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let t = tempfile::tempdir().unwrap();
        let chmod = |p: &Path, mode: u32| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let (open, safe) = (t.path().join("open"), t.path().join("safe"));
        std::fs::create_dir(&open).unwrap();
        std::fs::create_dir(&safe).unwrap();
        let (brew, sys) = (exe(&open, "rsync"), exe(&safe, "rsync"));
        let detect = |c: &[PathBuf]| {
            RsyncRunner::detect_from(Arc::new(FakeRunner::new("rsync  version 3.4.1")), c)
                .map(|r| r.program().to_path_buf())
        };
        let both = [brew.clone(), sys.clone()];
        assert_eq!(detect(&both).unwrap(), brew);
        // Its folder is writable by everyone: anyone could put another rsync there.
        chmod(&open, 0o777);
        assert_eq!(detect(&both).unwrap(), sys);
        assert!(matches!(
            detect(std::slice::from_ref(&brew)),
            Err(ArchiveError::RsyncNotFound)
        ));
        chmod(&open, 0o755);
        // The binary itself is.
        chmod(&brew, 0o757);
        assert_eq!(detect(&both).unwrap(), sys);
        chmod(&brew, 0o755);
        // A link in a safe folder to a binary in an open one (Homebrew links
        // `bin/rsync` into its Cellar).
        let link = safe.join("linked");
        std::os::unix::fs::symlink(&brew, &link).unwrap();
        assert_eq!(detect(&[link.clone(), sys.clone()]).unwrap(), link);
        chmod(&open, 0o777);
        assert_eq!(detect(&[link.clone(), sys.clone()]).unwrap(), sys);
        chmod(&open, 0o755);
        assert!(!trusted_program(&t.path().join("missing")));
        // Owner, group and mode: root or the user; group-writable only for the
        // administrators (as Homebrew's folders are).
        let me = std::fs::metadata(&safe).unwrap().uid();
        assert!(only_ours_to_change(me, 20, 0o755, me));
        assert!(only_ours_to_change(0, 0, 0o755, me));
        assert!(only_ours_to_change(me, ADMIN_GID, 0o775, me));
        assert!(only_ours_to_change(0, 0, 0o775, me));
        assert!(!only_ours_to_change(me, 20, 0o775, me), "another group");
        assert!(
            !only_ours_to_change(me + 1, ADMIN_GID, 0o755, me),
            "another account's"
        );
        assert!(!only_ours_to_change(me, ADMIN_GID, 0o777, me));
    }

    #[test]
    fn detect_default_paths_finds_system_rsync() {
        // Every macOS has /usr/bin/rsync; Linux CI may not.
        if Path::new("/usr/bin/rsync").exists() {
            let r = RsyncRunner::detect(Arc::new(SystemRunner)).unwrap();
            assert!(r.program().exists());
        }
    }

    #[test]
    fn args_are_safe_and_flavor_specific() {
        let t = tempfile::tempdir().unwrap();
        let p = exe(t.path(), "rsync");
        let v3 = RsyncRunner::detect_from(
            Arc::new(FakeRunner::new("rsync  version 3.2.7")),
            std::slice::from_ref(&p),
        )
        .unwrap();
        let a: Vec<String> = v3
            .args(
                Path::new("/s/sess"),
                Path::new("/Volumes/pics/Luxtable/sess/"),
                Some(Path::new("/tmp/ex.txt")),
                ".lt-archive-trash/T",
            )
            .into_iter()
            .map(|s| s.into_string().unwrap())
            .collect();
        assert_eq!(
            a,
            [
                "-rlt",
                "--safe-links",
                "--no-owner",
                "--no-group",
                "--stats",
                "--timeout=60",
                "--partial-dir=.lt-rsync-partial",
                "--backup",
                "--backup-dir=.lt-archive-trash/T",
                "--exclude=.lt/cache/",
                "--exclude=/.lt/index-snapshot.db",
                "--exclude=*.partial",
                "--exclude=.lt-rsync-partial/",
                "--exclude=.ds-rsync-partial/",
                "--exclude-from=/tmp/ex.txt",
                "--info=progress2",
                "--",
                "/s/sess/",
                "/Volumes/pics/Luxtable/sess/",
            ]
        );
        // Never a nanosecond window; the checksum pass runs on rsync 3 too.
        assert!(!a.iter().any(|x| x.starts_with("--modify-window")));
        assert!(
            v3.checksum_pass_args(Path::new("/a"), Path::new("/b"), None, "x")
                .contains(&"--checksum".into())
        );
        // A FAT target gets a 1 s window on both passes.
        let fat = v3.clone().with_modify_window(1);
        assert!(
            fat.args(Path::new("/a"), Path::new("/b"), None, "x")
                .contains(&"--modify-window=1".into())
        );
        assert!(
            fat.checksum_pass_args(Path::new("/a"), Path::new("/b"), None, "x")
                .contains(&"--modify-window=1".into())
        );
        assert!(format!("{fat:?}").contains("modify_window: 1"));
        let open = RsyncRunner::detect_from(Arc::new(FakeRunner::new("openrsync")), &[p]).unwrap();
        let a = open.args(Path::new("/a"), Path::new("/b"), None, "x");
        assert!(
            !a.iter()
                .any(|x| x == "--info=progress2" || x == "--modify-window=-1")
        );
        assert!(!a.iter().any(|x| x.to_string_lossy().contains("delete")));
        assert!(!a.iter().any(|x| x == "-a" || x == "--partial"));
        let cs: Vec<String> = open
            .checksum_pass_args(Path::new("/a"), Path::new("/b"), None, "x")
            .into_iter()
            .map(|s| s.into_string().unwrap())
            .collect();
        let pos = |x: &str| cs.iter().position(|a| a == x).unwrap();
        assert!(cs.contains(&"--checksum".to_owned()));
        // Excludes (cache) must precede the .lt/** include; catch-all exclude last.
        assert!(pos("--exclude=.lt/cache/") < pos("--include=.lt/**"));
        assert!(pos("--include=*.json") < pos("--exclude=*"));
        // Paths after "--": a name starting with "-" is never read as an option.
        assert_eq!(&cs[cs.len() - 3..], ["--", "/a/", "/b/"]);
        // The slow-to-hash checksum pass tolerates a longer silence.
        assert!(cs.contains(&"--timeout=600".to_owned()));
        assert!(!cs.contains(&"--timeout=60".to_owned()));
        // The snapshot is never backed up; its own pass replaces it in place.
        for pass in [
            open.args(Path::new("/a"), Path::new("/b"), None, "x"),
            open.checksum_pass_args(Path::new("/a"), Path::new("/b"), None, "x"),
        ] {
            assert!(pass.contains(&"--exclude=/.lt/index-snapshot.db".into()));
        }
        let sn: Vec<String> = open
            .snapshot_pass_args(Path::new("/a"), Path::new("/b"), Some(Path::new("/ex")))
            .into_iter()
            .map(|s| s.into_string().unwrap())
            .collect();
        assert!(!sn.iter().any(|x| x.starts_with("--backup")), "{sn:?}");
        // No pass copies a link that points out of the session.
        assert!(cs.contains(&"--safe-links".to_owned()) && sn.contains(&"--safe-links".to_owned()));
        let pos = |x: &str| sn.iter().position(|a| a == x).unwrap();
        assert!(pos("--exclude-from=/ex") < pos("--include=/.lt/index-snapshot.db"));
        assert!(pos("--include=/.lt/index-snapshot.db") < pos("--exclude=*"));
        assert_eq!(&sn[sn.len() - 3..], ["--", "/a/", "/b/"]);
        let sn = open.clone().with_modify_window(2);
        assert!(
            sn.snapshot_pass_args(Path::new("/a"), Path::new("/b"), None)
                .contains(&"--modify-window=2".into())
        );
    }

    #[test]
    fn exit_classification() {
        let src = Path::new("/s/sess");
        assert_eq!(
            classify_exit(Some(0), "", src).unwrap(),
            SyncResult::default()
        );
        assert_eq!(
            classify_exit(Some(24), "file has vanished: x", src)
                .unwrap()
                .warnings
                .len(),
            1
        );
        // rsync 3: unreadable source file.
        let v3 = "rsync: [sender] send_files failed to open \"/s/sess/b.ARW\": Permission denied (13)\n\
                  rsync error: some files/attrs were not transferred (see previous errors) (code 23) at main.c(1412) [sender=3.5.1]";
        let r = classify_exit(Some(23), v3, src).unwrap();
        assert!(
            r.warnings.is_empty(),
            "an unreadable original is not a mere warning"
        );
        assert_eq!(r.skipped, ["b.ARW: Permission denied (13)"]);
        // openrsync: names the source path.
        let open = "rsync(87962): error: /s/sess/b.ARW: open (2) in /x: Permission denied";
        assert_eq!(
            classify_exit(Some(23), open, src).unwrap().skipped,
            ["b.ARW: Permission denied"]
        );
        // Several files and a folder; duplicates collapse.
        let many = "rsync: [sender] send_files failed to open \"/s/sess/Capture/a.ARW\": Permission denied (13)\n\
                    rsync: [sender] opendir \"/s/sess/Private\" failed: Permission denied (13)\n\
                    rsync: [sender] send_files failed to open \"/s/sess/Capture/a.ARW\": Permission denied (13)";
        assert_eq!(
            parse_source_errors(many, src),
            [
                "Capture/a.ARW: Permission denied (13)",
                "Private: Permission denied (13)"
            ]
        );
        // A line that names no file keeps the stderr tail, so nothing is silent.
        let odd = "rsync: [sender] something odd happened";
        let r = classify_exit(Some(23), odd, src).unwrap();
        assert!(r.skipped[0].contains("something odd"), "{r:?}");
        assert_eq!(
            parse_source_errors("rsync: [sender] \"unterminated", src),
            [] as [std::string::String; 0]
        );
        assert_eq!(
            parse_source_errors("rsync: [sender] x \"/s/sess/q\"", src),
            ["q: unreadable"]
        );
        // Destination-side trouble is an error.
        for bad in [
            "rsync: write failed on \"/Volumes/pics/x\": No space left on device (28)",
            "rsync: [receiver] mkstemp failed: Permission denied (13)",
            "rsync: [sender] send_files failed to open \"/s/sess/a\"\nrsync: [generator] failed to set times",
            "",
        ] {
            assert!(
                matches!(
                    classify_exit(Some(23), bad, src),
                    Err(ArchiveError::Rsync { code: Some(23), .. })
                ),
                "{bad}"
            );
        }
        assert!(classify_exit(Some(12), open, src).is_err());
        assert!(classify_exit(None, "", src).is_err());
    }

    #[test]
    fn progress_parsing() {
        let p = parse_progress("      1,238,099  45%  115.13MB/s    0:00:10 (xfr#5, to-chk=10/20)")
            .unwrap();
        assert_eq!(p.bytes, 1_238_099);
        assert_eq!(p.percent, 45);
        assert!((p.bytes_per_sec - 115.13e6).abs() < 1.0);
        assert_eq!(p.eta, Some(Duration::from_secs(10)));
        assert_eq!(p.files_transferred, Some(5));
        assert_eq!(p.to_check, Some((10, 20)));
        let p = parse_progress("  32,768 100%   31.25kB/s    1:02:03 (xfr#1, ir-chk=1000/1005)")
            .unwrap();
        assert_eq!(p.eta, Some(Duration::from_secs(3723)));
        assert_eq!(p.to_check, Some((1000, 1005)));
        let p = parse_progress("0   0%    0.00B/s    0:00:00").unwrap();
        assert_eq!((p.files_transferred, p.to_check), (None, None));
        assert!((parse_progress("5 1% 2.5GB/s").unwrap().bytes_per_sec - 2.5e9).abs() < 1.0);
        for junk in [
            "sending incremental file list",
            "Capture/DSC0001.ARW",
            "",
            "12 abc",
            "1 5% fast",
            "1 5% 3XB/s",
            "1 5% 3/s",
        ] {
            assert!(parse_progress(junk).is_none(), "{junk}");
        }
    }

    /// The `--stats` summaries rsync 3.4 and openrsync print (captured from both).
    const RSYNC3_STATS: &str = "Number of files: 1,204 (reg: 1,180, dir: 24)
Number of created files: 3 (reg: 2, dir: 1)
Number of deleted files: 0
Number of regular files transferred: 2
Total file size: 30,500,000 bytes
Total transferred file size: 305,000 bytes
Literal data: 305,000 bytes
Matched data: 0 bytes
File list size: 0
Total bytes sent: 305,271
Total bytes received: 66

sent 305,271 bytes  received 66 bytes  610,674.00 bytes/sec
total size is 30,500,000  speedup is 99.89";
    const OPENRSYNC_STATS: &str = "Number of files: 4
Number of files transferred: 2
Total file size: 305000 B
Total transferred file size: 305000 B
Unmatched data: 305000 B
Matched data: 0 B
File list size: 91 B
Total sent: 305241 B
Total received: 70 B

sent 305241 bytes  received 70 bytes  145386190 bytes/sec
total size is 305000  speedup is 1.00";

    fn stats_of(text: &str) -> RunStats {
        let mut s = RunStats::default();
        for l in text.lines() {
            parse_stats_line(l, &mut s);
        }
        s
    }

    #[test]
    fn stats_parsing() {
        let full = |b, f, c| RunStats {
            bytes_transferred: Some(b),
            files_transferred: Some(f),
            files_checked: Some(c),
        };
        assert_eq!(stats_of(RSYNC3_STATS), full(305_000, 2, 1180));
        // openrsync counts folders among the files it checked.
        assert_eq!(stats_of(OPENRSYNC_STATS), full(305_000, 2, 4));
        // rsync 2.6.
        assert_eq!(
            stats_of(
                "Number of files: 7\nNumber of files transferred: 1\nTotal transferred file size: 12 bytes"
            ),
            full(12, 1, 7)
        );
        // Progress, file names and garbled numbers say nothing.
        assert_eq!(
            stats_of("  100 50%  1.00MB/s 0:00:01\nCapture/a: b.ARW\nNumber of files: lots\n"),
            RunStats::default()
        );
        // Passes add up what they sent; the first pass says what was checked.
        let two = full(10, 1, 100).then(full(5, 2, 3));
        assert_eq!(two, full(15, 3, 100));
        let partial = RunStats {
            bytes_transferred: Some(7),
            ..RunStats::default()
        };
        assert_eq!(
            RunStats::default().then(partial).then(RunStats::default()),
            partial
        );
        assert_eq!(
            RunStats {
                bytes_transferred: Some(u64::MAX),
                ..RunStats::default()
            }
            .then(partial)
            .bytes_transferred,
            Some(u64::MAX)
        );
    }

    #[test]
    fn sync_adds_up_the_stats_of_its_passes() {
        let t = tempfile::tempdir().unwrap();
        let p = exe(t.path(), "rsync");
        let mut fake = FakeRunner::new("openrsync: protocol version 29");
        fake.lines = OPENRSYNC_STATS.lines().map(str::to_owned).collect();
        let r = RsyncRunner::detect_from(Arc::new(fake), std::slice::from_ref(&p)).unwrap();
        let res = r
            .sync(
                Path::new("/a"),
                Path::new("/b"),
                &[],
                "x",
                &mut |_| {},
                &AtomicBool::new(false),
            )
            .unwrap();
        // Three passes, each reporting the same summary.
        assert_eq!(
            res.stats,
            RunStats {
                bytes_transferred: Some(915_000),
                files_transferred: Some(6),
                files_checked: Some(4),
            }
        );
        // No summary at all (an rsync that prints none): nothing is known.
        let fake = FakeRunner::new("openrsync: protocol version 29");
        let r = RsyncRunner::detect_from(Arc::new(fake), std::slice::from_ref(&p)).unwrap();
        let res = r
            .sync(
                Path::new("/a"),
                Path::new("/b"),
                &[],
                "x",
                &mut |_| {},
                &AtomicBool::new(false),
            )
            .unwrap();
        assert_eq!(res.stats, RunStats::default());
    }

    #[test]
    fn sync_maps_exit_codes_and_reports_progress() {
        let t = tempfile::tempdir().unwrap();
        let p = exe(t.path(), "rsync");
        let mut fake = FakeRunner::new("rsync  version 3.4.1");
        fake.lines = vec![
            "file.ARW".into(),
            "  100 50%  1.00MB/s 0:00:01 (xfr#1, to-chk=1/2)".into(),
        ];
        let r = RsyncRunner::detect_from(Arc::new(fake), std::slice::from_ref(&p)).unwrap();
        let mut seen = vec![];
        let ok = r
            .sync(
                Path::new("/a"),
                Path::new("/b"),
                &[],
                "x",
                &mut |p| seen.push(p.bytes),
                &AtomicBool::new(false),
            )
            .unwrap();
        assert_eq!(ok.warnings, [] as [std::string::String; 0]);
        assert_eq!(seen, [100, 100, 100], "main, checksum and snapshot passes");

        let run = |code, io_error, cancel: bool| {
            let mut f = FakeRunner::new("rsync  version 3.4.1");
            f.code = code;
            f.io_error = io_error;
            f.stderr =
                "l1\nl2\nl3\nl4\nl5\nrsync error: some files could not be transferred (code 23)"
                    .into();
            let r = RsyncRunner::detect_from(Arc::new(f), std::slice::from_ref(&p)).unwrap();
            r.sync(
                Path::new("/a"),
                Path::new("/b"),
                &[],
                "x",
                &mut |_| {},
                &AtomicBool::new(cancel),
            )
        };
        assert_eq!(run(Some(24), false, false).unwrap().warnings.len(), 1);
        match run(Some(23), false, false) {
            Err(ArchiveError::Rsync {
                code: Some(23),
                stderr,
            }) => {
                assert!(
                    stderr.contains("code 23") && !stderr.contains("l1"),
                    "{stderr}"
                );
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            run(None, false, false),
            Err(ArchiveError::Rsync { code: None, .. })
        ));
        assert!(matches!(
            run(Some(0), true, false),
            Err(ArchiveError::Io { .. })
        ));
        assert!(matches!(
            run(Some(0), false, true),
            Err(ArchiveError::Cancelled)
        ));
    }

    #[test]
    fn system_runner_streams_lines_and_codes() {
        let spec = CommandSpec {
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "printf 'a\\rb\\nc'; echo err >&2; exit 3".into(),
            ],
        };
        let mut lines = vec![];
        let out = SystemRunner
            .run(
                &spec,
                &mut |l| lines.push(l.to_owned()),
                &AtomicBool::new(false),
            )
            .unwrap();
        assert_eq!(lines, ["a", "b", "c"]);
        assert_eq!(out.code, Some(3));
        assert_eq!(out.stderr.trim(), "err");
        let missing = CommandSpec {
            program: "/nonexistent/rsync".into(),
            args: vec![],
        };
        assert!(
            SystemRunner
                .run(&missing, &mut |_| {}, &AtomicBool::new(false))
                .is_err()
        );
    }

    #[test]
    fn system_runner_kills_on_cancel() {
        let spec = CommandSpec {
            program: "/bin/sleep".into(),
            args: vec!["30".into()],
        };
        let t0 = std::time::Instant::now();
        let out = SystemRunner
            .run(&spec, &mut |_| {}, &AtomicBool::new(true))
            .unwrap();
        assert!(t0.elapsed() < Duration::from_secs(5));
        assert_eq!(out.code, None, "killed by signal");
    }

    // ------------------------------------------------------------ parallel copy ---

    type Script = dyn Fn(&CommandSpec, &mut dyn FnMut(&str), &AtomicBool) -> io::Result<CommandOutput>
        + Send
        + Sync;

    /// Runner whose behaviour per command is a closure; `--version` is answered here.
    struct ScriptRunner {
        version: String,
        calls: Mutex<Vec<CommandSpec>>,
        /// The `--files-from` lists the streams were given (read while they exist).
        lists: Mutex<Vec<Vec<String>>>,
        script: Box<Script>,
    }

    impl CommandRunner for ScriptRunner {
        fn run(
            &self,
            cmd: &CommandSpec,
            on_line: &mut dyn FnMut(&str),
            cancel: &AtomicBool,
        ) -> io::Result<CommandOutput> {
            if cmd.args == ["--version"] {
                on_line(&self.version);
                return Ok(ok(0));
            }
            self.calls.lock().unwrap().push(cmd.clone());
            if let Some(f) = files_from_of(cmd) {
                let names = std::fs::read_to_string(f).unwrap();
                let names = names.lines().map(str::to_owned).collect();
                self.lists.lock().unwrap().push(names);
            }
            (self.script)(cmd, on_line, cancel)
        }
    }

    fn ok(code: i32) -> CommandOutput {
        CommandOutput {
            code: Some(code),
            stderr: String::new(),
        }
    }

    fn has(cmd: &CommandSpec, arg: &str) -> bool {
        cmd.args.iter().any(|a| a == arg)
    }

    fn files_from_of(cmd: &CommandSpec) -> Option<String> {
        cmd.args.iter().find_map(|a| {
            a.to_string_lossy()
                .strip_prefix("--files-from=")
                .map(str::to_owned)
        })
    }

    /// A runner for `version` driving `script`, and a destination folder that exists.
    fn scripted(
        version: &str,
        script: impl Fn(&CommandSpec, &mut dyn FnMut(&str), &AtomicBool) -> io::Result<CommandOutput>
        + Send
        + Sync
        + 'static,
    ) -> (RsyncRunner, Arc<ScriptRunner>, tempfile::TempDir) {
        let t = tempfile::tempdir().unwrap();
        let p = exe(t.path(), "rsync");
        std::fs::create_dir(t.path().join("dest")).unwrap();
        let fake = Arc::new(ScriptRunner {
            version: version.into(),
            calls: Mutex::default(),
            lists: Mutex::default(),
            script: Box::new(script),
        });
        let r = RsyncRunner::detect_from(fake.clone(), &[p]).unwrap();
        (r, fake, t)
    }

    /// What a dry run of a session with `n` originals (each with a sidecar) lists.
    fn listing(n: u64) -> Vec<String> {
        let mut l = vec![
            "cd+++++++++ 96 Capture/".to_owned(),
            "cd+++++++++ 96 Capture/.lt/".to_owned(),
            ">f+++++++++ 2 .lt/settings.json".to_owned(),
        ];
        for i in 1..=n {
            l.push(format!(">f+++++++++ {} Capture/DSC{i:04}.ARW", 1000 * i));
            l.push(format!(
                ">f+++++++++ 20 Capture/.lt/settings/DSC{i:04}.ARW.json"
            ));
        }
        l.push("Number of files: 99 (reg: 90, dir: 9)".into());
        l.push("Number of regular files transferred: 99".into());
        l
    }

    fn list_into(on_line: &mut dyn FnMut(&str), n: u64) {
        for l in listing(n) {
            on_line(&l);
        }
    }

    fn sync_into(r: &RsyncRunner, t: &tempfile::TempDir) -> Result<SyncResult, ArchiveError> {
        r.sync(
            Path::new("/s/sess"),
            &t.path().join("dest"),
            &[],
            "trash/T",
            &mut |_| {},
            &AtomicBool::new(false),
        )
    }

    #[test]
    fn listed_files_and_which_are_originals() {
        assert_eq!(
            parse_listed(">f+++++++++ 49960448 Capture/DSC1.ARW"),
            Some((49_960_448, "Capture/DSC1.ARW".into()))
        );
        // openrsync's shorter item string; a name with spaces; a changed file.
        assert_eq!(
            parse_listed(">f+++++++ 3 Capture/sp ace.ARW"),
            Some((3, "Capture/sp ace.ARW".into()))
        );
        assert_eq!(
            parse_listed(">f.st...... 1,024 Selects/a.ARW"),
            Some((1024, "Selects/a.ARW".into()))
        );
        for other in [
            "cd+++++++++ 96 Capture/",
            "cL+++++++++ 4 link -> x",
            ">f+++++++++ 3 Capture/new\\#012line.ARW",
            ">f+++++++++ 3 \\#303\\#251t\\#303\\#251/a.ARW",
            ">f+++++++++ 3 #top/a.ARW",
            ">f+++++++++ 3 ;top/a.ARW",
            ">f+++++++++ 3  lead.ARW",
            ">f+++++++++ 3 trail.ARW ",
            ">f+++++++++ lots Capture/a.ARW",
            ">f+++++++++ 3 ",
            ">f+++++++++",
            "Number of files: 4",
            "",
        ] {
            assert_eq!(parse_listed(other), None, "{other}");
        }
        assert!(is_original("Capture/DSC1.ARW"));
        assert!(is_original("Developed/Capture/DSC1.jpg"));
        assert!(is_original("Capture/.ltx/a.ARW"));
        for not in [
            ".lt/settings.json",
            "Capture/.lt/settings/DSC1.ARW.json",
            ".lt/state.db",
            "Capture/DSC1.ARW.xmp",
            "Capture/DSC1.XMP",
            "Capture/notes.JSON",
        ] {
            assert!(!is_original(not), "{not}");
        }
    }

    #[test]
    fn lists_are_split_by_size() {
        let files = |sizes: &[u64]| -> Vec<(u64, String)> {
            sizes.iter().map(|s| (*s, format!("f{s}"))).collect()
        };
        let lists = split_by_size(files(&[10, 9, 8, 7, 6, 5, 4, 3, 2, 1]), 4);
        assert_eq!(lists.len(), 4);
        let load = |l: &Vec<String>| -> u64 {
            l.iter()
                .map(|n| n[1..].parse::<u64>().unwrap())
                .sum::<u64>()
        };
        let loads: Vec<u64> = lists.iter().map(load).collect();
        assert_eq!(loads.iter().sum::<u64>(), 55);
        assert!(
            loads.iter().max().unwrap() - loads.iter().min().unwrap() <= 2,
            "{loads:?}"
        );
        // Every file once.
        let mut all: Vec<String> = lists.concat();
        all.sort();
        let mut want: Vec<String> = files(&[10, 9, 8, 7, 6, 5, 4, 3, 2, 1])
            .into_iter()
            .map(|f| f.1)
            .collect();
        want.sort();
        assert_eq!(all, want);
        // Equal sizes go round, never leaving a list empty; never more lists than files.
        assert!(
            split_by_size(files(&[5, 5, 5, 5]), 4)
                .iter()
                .all(|l| l.len() == 1)
        );
        assert_eq!(split_by_size(files(&[1, 2]), 8).len(), 2);
        assert_eq!(split_by_size(files(&[1, 2]), 0), [["f2", "f1"]]);
        assert_eq!(split_by_size(Vec::new(), 4), [[] as [String; 0]]);
    }

    #[test]
    fn progress_of_the_streams_adds_up() {
        let p = |bytes, rate, files| StreamProgress {
            bytes,
            bytes_per_sec: rate,
            files,
        };
        let sum = add_up_progress(&[p(100, 10.0, 1), p(300, 30.0, 2), p(0, 0.0, 0)], 1000);
        assert_eq!(sum.bytes, 400);
        assert_eq!(sum.percent, 40);
        assert!((sum.bytes_per_sec - 40.0).abs() < 1e-9);
        assert_eq!(sum.eta, Some(Duration::from_secs(15)));
        assert_eq!(sum.files_transferred, Some(3));
        assert_eq!(sum.to_check, None);
        // Nothing moving yet: no ETA. More than planned (a file grew): 100 %.
        assert_eq!(add_up_progress(&[p(0, 0.0, 0)], 10).eta, None);
        assert_eq!(add_up_progress(&[p(20, 1.0, 1)], 10).percent, 100);
        assert_eq!(add_up_progress(&[], 0).percent, 100);
    }

    #[test]
    fn every_stream_keeps_the_safety_args() {
        let t = tempfile::tempdir().unwrap();
        let p = exe(t.path(), "rsync");
        for version in ["rsync  version 3.4.1", "openrsync: protocol version 29"] {
            let r = RsyncRunner::detect_from(
                Arc::new(FakeRunner::new(version)),
                std::slice::from_ref(&p),
            )
            .unwrap()
            .with_modify_window(1);
            let s: Vec<String> = r
                .stream_args(
                    Path::new("/a"),
                    Path::new("/b"),
                    Some(Path::new("/ex")),
                    "trash/T",
                    Path::new("/list"),
                )
                .into_iter()
                .map(|s| s.into_string().unwrap())
                .collect();
            for want in [
                "-rlt",
                "--safe-links",
                "--partial-dir=.lt-rsync-partial",
                "--backup",
                "--backup-dir=trash/T",
                "--exclude-from=/ex",
                "--exclude=.lt/cache/",
                "--modify-window=1",
                "--stats",
                "--timeout=60",
                "--files-from=/list",
            ] {
                assert!(s.contains(&want.to_owned()), "{version}: {want} in {s:?}");
            }
            assert!(!s.iter().any(|a| a.starts_with("--del") || a == "--inplace"));
            assert_eq!(&s[s.len() - 3..], ["--", "/a/", "/b/"]);
            assert_eq!(
                s.contains(&"--info=progress2".to_owned()),
                r.flavor().supports_progress2()
            );
            // The listing is a dry run of the main pass, with no progress.
            let l: Vec<String> = r
                .list_args(Path::new("/a"), Path::new("/b"), None, "trash/T")
                .into_iter()
                .map(|s| s.into_string().unwrap())
                .collect();
            assert!(l.contains(&"--dry-run".to_owned()));
            assert!(l.contains(&"--out-format=%i %l %n".to_owned()));
            assert!(l.contains(&"--backup-dir=trash/T".to_owned()));
            assert!(!l.contains(&"--info=progress2".to_owned()));
            assert_eq!(&l[l.len() - 3..], ["--", "/a/", "/b/"]);
        }
        assert!(RsyncFlavor::Openrsync.supports_parallel());
        assert!(
            !RsyncFlavor::Legacy {
                version: "2.6.9".into()
            }
            .supports_parallel()
        );
    }

    #[test]
    fn new_originals_go_in_parallel_streams_then_the_usual_passes() {
        let (r, fake, t) = scripted("rsync  version 3.4.1", |cmd, on_line, _| {
            if has(cmd, "--dry-run") {
                list_into(on_line, 20);
            } else if files_from_of(cmd).is_some() {
                on_line("  5,000 50%  1.00MB/s 0:00:01 (xfr#2, to-chk=0/5)");
                on_line("Number of files: 5 (reg: 5, dir: 0)");
                on_line("Number of regular files transferred: 5");
                on_line("Total transferred file size: 10,000 bytes");
            } else {
                on_line("Number of files: 41 (reg: 41, dir: 0)");
                on_line("Number of regular files transferred: 1");
                on_line("Total transferred file size: 7 bytes");
            }
            Ok(ok(0))
        });
        let mut seen = Vec::new();
        let res = r
            .sync(
                Path::new("/s/sess"),
                &t.path().join("dest"),
                &[],
                "trash/T",
                &mut |p| seen.push(p.clone()),
                &AtomicBool::new(false),
            )
            .unwrap();
        let calls = fake.calls.lock().unwrap();
        // Dry run, 4 streams, main, checksum and snapshot passes.
        assert_eq!(calls.len(), 8, "{calls:?}");
        assert!(has(&calls[0], "--dry-run"));
        assert!(calls[1..5].iter().all(|c| files_from_of(c).is_some()));
        assert!(calls[5..].iter().all(|c| files_from_of(c).is_none()));
        // The streams share the originals, each once, sidecars and .lt/ left out.
        let lists = fake.lists.lock().unwrap();
        assert_eq!(lists.len(), 4);
        assert!(lists.iter().all(|l| l.len() == 5), "{lists:?}");
        let mut all = lists.concat();
        all.sort();
        let want: Vec<String> = (1..=20).map(|i| format!("Capture/DSC{i:04}.ARW")).collect();
        assert_eq!(all, want);
        // What was sent adds up over every stream and pass; what was checked is
        // the main pass's.
        assert_eq!(
            res.stats,
            RunStats {
                bytes_transferred: Some(4 * 10_000 + 3 * 7),
                files_transferred: Some(4 * 5 + 3),
                files_checked: Some(41),
            }
        );
        // One progress figure for all streams: of the 210,000 bytes they were given.
        let last = seen.iter().rfind(|p| p.to_check.is_none()).unwrap();
        assert_eq!(last.bytes, 20_000);
        assert_eq!(last.percent, 9);
        assert_eq!(last.files_transferred, Some(8));
        assert!((last.bytes_per_sec - 4e6).abs() < 1.0);
    }

    #[test]
    fn the_usual_passes_alone_when_streams_are_not_worth_it() {
        let script = |n: u64| {
            move |cmd: &CommandSpec, on_line: &mut dyn FnMut(&str), _: &AtomicBool| {
                if has(cmd, "--dry-run") {
                    list_into(on_line, n);
                }
                Ok(ok(0))
            }
        };
        // A handful of originals: the dry run, then the usual three passes.
        let (r, fake, t) = scripted(
            "rsync  version 3.4.1",
            script(MIN_PARALLEL_FILES as u64 - 1),
        );
        sync_into(&r, &t).unwrap();
        assert_eq!(fake.calls.lock().unwrap().len(), 4);
        assert!(fake.lists.lock().unwrap().is_empty());
        // One stream asked for: no dry run at all.
        let (r, fake, t) = scripted("rsync  version 3.4.1", script(50));
        sync_into(&r.with_streams(1), &t).unwrap();
        assert_eq!(fake.calls.lock().unwrap().len(), 3);
        // rsync 2: no parallel copy.
        let (r, fake, t) = scripted("rsync  version 2.6.9", script(50));
        sync_into(&r, &t).unwrap();
        assert_eq!(fake.calls.lock().unwrap().len(), 3);
        // No destination folder yet: the streams would race to create it.
        let (r, fake, t) = scripted("rsync  version 3.4.1", script(50));
        std::fs::remove_dir(t.path().join("dest")).unwrap();
        sync_into(&r, &t).unwrap();
        assert_eq!(fake.calls.lock().unwrap().len(), 3);
        // openrsync runs them: here as many streams as files, one file each.
        let (r, fake, t) = scripted("openrsync: protocol version 29", script(8));
        sync_into(&r.with_streams(8), &t).unwrap();
        assert_eq!(fake.calls.lock().unwrap().len(), 1 + 8 + 3);
        // A dry run that fails (or can't start) leaves it to the usual passes.
        for fail in [Some(12), None] {
            let (r, fake, t) = scripted("rsync  version 3.4.1", move |cmd, on_line, _| {
                if has(cmd, "--dry-run") {
                    list_into(on_line, 50);
                    return fail
                        .map_or_else(|| Err(io::Error::other("spawn failed")), |c| Ok(ok(c)));
                }
                Ok(ok(0))
            });
            sync_into(&r, &t).unwrap();
            assert_eq!(fake.calls.lock().unwrap().len(), 4, "{fail:?}");
        }
    }

    #[test]
    fn stream_exits_count_like_the_main_pass() {
        let stream_exit = |code: Option<i32>, stderr: &'static str| {
            scripted("rsync  version 3.4.1", move |cmd, on_line, stop| {
                if has(cmd, "--dry-run") {
                    list_into(on_line, 20);
                    return Ok(ok(0));
                }
                let Some(list) = files_from_of(cmd) else {
                    return Ok(ok(0));
                };
                // The stream holding DSC0020 (the biggest, so the first list) fails;
                // the others wait until they're stopped.
                if std::fs::read_to_string(list).unwrap().contains("DSC0020") {
                    return Ok(CommandOutput {
                        code,
                        stderr: stderr.into(),
                    });
                }
                if code == Some(11) {
                    let t0 = std::time::Instant::now();
                    while !stop.load(Ordering::Relaxed) {
                        assert!(t0.elapsed() < Duration::from_secs(10), "never stopped");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    return Ok(CommandOutput {
                        code: None,
                        stderr: String::new(),
                    });
                }
                Ok(ok(0))
            })
        };
        // Destination trouble fails the run, stops the other streams, and the
        // failure (not a stopped stream) is what's reported; no main pass runs.
        let (r, fake, t) = stream_exit(Some(11), "rsync: write failed: No space left on device");
        match sync_into(&r, &t) {
            Err(ArchiveError::Rsync {
                code: Some(11),
                stderr,
            }) => assert!(stderr.contains("No space"), "{stderr}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(fake.calls.lock().unwrap().len(), 5);
        // A file gone since the dry run (rsync 3: exit 23, sender side) is the main
        // pass's to report: it isn't listed as skipped.
        let (r, _, t) = stream_exit(
            Some(23),
            "rsync: [sender] link_stat \"/s/sess/Capture/DSC0020.ARW\" failed: No such file or directory (2)",
        );
        let res = sync_into(&r, &t).unwrap();
        assert!(res.skipped.is_empty(), "{res:?}");
        // Vanished while sent: the usual warning, once.
        let (r, _, t) = stream_exit(Some(24), "file has vanished: x");
        assert_eq!(sync_into(&r, &t).unwrap().warnings.len(), 1);
        // A stream that can't start fails the run.
        let (r, _, t) = scripted("rsync  version 3.4.1", |cmd, on_line, _| {
            if has(cmd, "--dry-run") {
                list_into(on_line, 20);
            } else if files_from_of(cmd).is_some() {
                return Err(io::Error::other("spawn failed"));
            }
            Ok(ok(0))
        });
        assert!(matches!(sync_into(&r, &t), Err(ArchiveError::Io { .. })));
    }

    #[test]
    fn stop_stops_every_stream() {
        let running = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stopped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (r2, s2) = (running.clone(), stopped.clone());
        let (r, fake, t) = scripted("rsync  version 3.4.1", move |cmd, on_line, stop| {
            if has(cmd, "--dry-run") {
                list_into(on_line, 20);
                return Ok(ok(0));
            }
            r2.fetch_add(1, Ordering::SeqCst);
            let t0 = std::time::Instant::now();
            while !stop.load(Ordering::Relaxed) {
                assert!(t0.elapsed() < Duration::from_secs(10), "never stopped");
                on_line("  1,000 1%  1.00MB/s 0:01:00 (xfr#0, to-chk=5/5)");
                std::thread::sleep(Duration::from_millis(5));
            }
            s2.fetch_add(1, Ordering::SeqCst);
            Ok(CommandOutput {
                code: None,
                stderr: String::new(),
            })
        });
        let cancel = AtomicBool::new(false);
        let t0 = std::time::Instant::now();
        let res = std::thread::scope(|s| {
            s.spawn(|| {
                while running.load(Ordering::SeqCst) < 4 {
                    std::thread::sleep(Duration::from_millis(5));
                }
                cancel.store(true, Ordering::Relaxed);
            });
            r.sync(
                Path::new("/s/sess"),
                &t.path().join("dest"),
                &[],
                "trash/T",
                &mut |_| {},
                &cancel,
            )
        });
        assert!(matches!(res, Err(ArchiveError::Cancelled)), "{res:?}");
        assert_eq!(stopped.load(Ordering::SeqCst), 4, "every stream stopped");
        assert!(t0.elapsed() < Duration::from_secs(5));
        assert_eq!(fake.calls.lock().unwrap().len(), 5, "no pass after a Stop");
        // Stopped during the dry run: nothing else runs.
        let (r, fake, t) = scripted("rsync  version 3.4.1", |_, _, _| Ok(ok(0)));
        let res = r.sync(
            Path::new("/s/sess"),
            &t.path().join("dest"),
            &[],
            "trash/T",
            &mut |_| {},
            &AtomicBool::new(true),
        );
        assert!(matches!(res, Err(ArchiveError::Cancelled)));
        assert_eq!(fake.calls.lock().unwrap().len(), 1);
    }
}
