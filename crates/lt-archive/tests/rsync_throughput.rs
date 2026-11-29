//! Archive throughput on a real target (docs/BENCHMARKS.md, "Archive"). Ignored: it
//! needs a session folder and a target folder, normally on a network share.
//!
//! ```sh
//! LT_ARCHIVE_SRC=/path/to/session LT_ARCHIVE_DEST=/Volumes/share/scratch/session \
//! LT_ARCHIVE_RSYNC=/opt/homebrew/bin/rsync LT_ARCHIVE_STREAMS=4 \
//! cargo test --release -p lt-archive --test rsync_throughput -- --ignored --nocapture
//! ```
//!
//! Runs one archive (`RsyncRunner::sync`, every pass) of the source into the
//! destination (created if missing) and prints the time and the MB/s of what it sent.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use lt_archive::{RsyncRunner, SystemRunner};

#[test]
#[ignore = "needs LT_ARCHIVE_SRC and LT_ARCHIVE_DEST"]
fn archive_throughput() {
    let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
    let src = PathBuf::from(var("LT_ARCHIVE_SRC"));
    let dest = PathBuf::from(var("LT_ARCHIVE_DEST"));
    let program = std::env::var("LT_ARCHIVE_RSYNC").unwrap_or_else(|_| "/usr/bin/rsync".into());
    let streams: usize = std::env::var("LT_ARCHIVE_STREAMS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(lt_archive::rsync::PARALLEL_STREAMS);
    std::fs::create_dir_all(&dest).unwrap();
    let rsync = RsyncRunner::detect_from(Arc::new(SystemRunner), &[PathBuf::from(&program)])
        .unwrap()
        .with_streams(streams);
    let t0 = Instant::now();
    let res = rsync
        .sync(
            &src,
            &dest,
            &[],
            ".lt-archive-trash/bench",
            &mut |_| {},
            &AtomicBool::new(false),
        )
        .unwrap();
    let secs = t0.elapsed().as_secs_f64();
    let bytes = res.stats.bytes_transferred.unwrap_or(0);
    #[allow(clippy::cast_precision_loss)]
    let mbs = bytes as f64 / 1e6 / secs;
    println!(
        "RESULT program={program} streams={streams} secs={secs:.2} bytes={bytes} files={} mb_s={mbs:.1}",
        res.stats.files_transferred.unwrap_or(0)
    );
    assert!(res.skipped.is_empty(), "{:?}", res.skipped);
}
