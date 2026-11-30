//! Object storage upload throughput on a simulated network (docs/BENCHMARKS.md,
//! "Archive"). Ignored: it writes a large session (200 × 49 MB by default) and takes
//! minutes.
//!
//! ```sh
//! LT_BENCH_DIR=/path/to/scratch LT_BENCH_PROFILE=lan LT_BENCH_WORKERS=1,2,4,8 \
//! cargo test --release -p lt-archive --test object_throughput -- --ignored --nocapture
//! ```
//!
//! `LT_BENCH_DIR` gets a session of `LT_BENCH_FILES` (200) files of `LT_BENCH_MB` (49) MB,
//! made once and reused (delete it afterwards). Each run archives it with
//! `ObjectDestination::archive` into an empty bucket of [`Sink`], an S3 that keeps only
//! sizes and metadata, behind [`Link`]: every request waits one round trip plus its
//! body at a per-connection rate, and all requests share an aggregate rate. The runs
//! are interleaved (each repetition goes through every worker count) and the median of
//! `LT_BENCH_REPS` (3) is printed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use lt_archive::object::{
    Credentials, ObjectDestination, ObjectStoreConfig, Request, Response, Transport,
};
use lt_archive::{Destination, SessionSource};

/// The network between the Mac and the bucket.
struct Link {
    rtt: Duration,
    /// Bytes per second one connection (one request at a time) gets.
    per_connection: f64,
    /// Bytes per second all of them share.
    aggregate: f64,
    /// When the shared link is next free.
    free_at: Mutex<Instant>,
}

impl Link {
    fn profile(name: &str) -> Self {
        let (rtt_ms, per, agg) = match name {
            // A server on the LAN (10 GbE), TLS: one connection ~100 MB/s.
            "lan" => (2, 100e6, 1000e6),
            // A cloud bucket over a fast uplink: 30 ms away, ~50 MB/s per connection
            // (TCP window over that RTT), 2 Gb/s in all.
            "internet" => (30, 50e6, 250e6),
            // No network at all: what the Mac's own work (reading, hashing) allows.
            "none" => (0, f64::INFINITY, f64::INFINITY),
            other => panic!("unknown profile {other} (lan, internet, none)"),
        };
        Self {
            rtt: Duration::from_millis(rtt_ms),
            per_connection: per,
            aggregate: agg,
            free_at: Mutex::new(Instant::now()),
        }
    }

    /// Wait as long as `bytes` take on this link.
    fn carry(&self, bytes: usize) {
        let now = Instant::now();
        let own = now + Duration::from_secs_f64(bytes as f64 / self.per_connection);
        let shared = {
            let mut free = self.free_at.lock().unwrap();
            let start = (*free).max(now);
            *free = start + Duration::from_secs_f64(bytes as f64 / self.aggregate);
            *free
        };
        let done = own.max(shared) + self.rtt;
        std::thread::sleep(done.saturating_duration_since(Instant::now()));
    }
}

#[derive(Default)]
struct Stored {
    size: usize,
    meta: Vec<(String, String)>,
    /// Small bodies only (the owner marker is read back).
    small: Option<Vec<u8>>,
}

/// Just enough S3 for an archive run, keeping sizes and metadata, not the bytes.
/// `ETag`s aren't MD5s, so the client doesn't compare them (it still sends
/// `Content-MD5` and computes it).
#[derive(Default)]
struct Sink {
    objects: Mutex<BTreeMap<String, Stored>>,
    /// Upload id → the object it becomes (its size growing with each part).
    uploads: Mutex<BTreeMap<String, (String, Stored)>>,
    next_upload: AtomicUsize,
}

fn key_and_query(url: &str) -> (String, String) {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let path = rest.split_once('/').map_or("", |(_, p)| p);
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    // Path-style: the first segment is the bucket.
    let key = path.split_once('/').map_or("", |(_, k)| k);
    // Every name here is plain ASCII: nothing to decode.
    (key.to_owned(), query.to_owned())
}

impl Sink {
    fn handle(&self, r: &Request) -> Response {
        let (key, query) = key_and_query(&r.url);
        let meta = || {
            r.headers
                .iter()
                .filter(|(k, _)| k.to_ascii_lowercase().starts_with("x-amz-meta-"))
                .cloned()
                .collect::<Vec<_>>()
        };
        let mut objects = self.objects.lock().unwrap();
        match (r.method.as_str(), key.is_empty()) {
            ("HEAD", true) => Response::new(200, ""),
            ("GET", true) => Response::new(
                200,
                "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>",
            ),
            ("HEAD", false) => match objects.get(&key) {
                Some(o) => {
                    let mut a = Response::new(200, "")
                        .with_header("Content-Length", o.size.to_string())
                        .with_header("ETag", "\"sink\"");
                    for (k, v) in &o.meta {
                        a = a.with_header(k, v.clone());
                    }
                    a
                }
                None => Response::new(404, ""),
            },
            ("GET", false) => match objects.get(&key).and_then(|o| o.small.clone()) {
                Some(b) => Response::new(200, b),
                None => Response::new(404, "<Error><Code>NoSuchKey</Code></Error>"),
            },
            ("POST", false) if query == "uploads" => {
                let mut u = self.uploads.lock().unwrap();
                let id = format!("u{}", self.next_upload.fetch_add(1, Ordering::Relaxed));
                let o = Stored {
                    meta: meta(),
                    ..Stored::default()
                };
                u.insert(id.clone(), (key, o));
                Response::new(
                    200,
                    format!(
                        "<InitiateMultipartUploadResult><UploadId>{id}</UploadId></InitiateMultipartUploadResult>"
                    ),
                )
            }
            ("PUT", false) if query.contains("uploadId=") => {
                let id = query.split("uploadId=").nth(1).unwrap_or_default();
                if let Some(u) = self.uploads.lock().unwrap().get_mut(id) {
                    u.1.size += r.body.len();
                }
                Response::new(200, "").with_header("ETag", "\"part\"")
            }
            ("POST", false) => {
                let id = query.split("uploadId=").nth(1).unwrap_or_default();
                let Some((k, o)) = self.uploads.lock().unwrap().remove(id) else {
                    return Response::new(404, "<Error><Code>NoSuchUpload</Code></Error>");
                };
                objects.insert(k, o);
                Response::new(
                    200,
                    "<CompleteMultipartUploadResult><ETag>\"sinkmultipart\"</ETag></CompleteMultipartUploadResult>",
                )
            }
            ("PUT", false) => {
                objects.insert(
                    key,
                    Stored {
                        size: r.body.len(),
                        meta: meta(),
                        small: (r.body.len() <= 4096).then(|| r.body.clone()),
                    },
                );
                Response::new(200, "").with_header("ETag", "\"sink\"")
            }
            _ => Response::new(405, ""),
        }
    }
}

/// The sink behind the link.
struct Net {
    sink: Sink,
    link: Link,
}

impl Transport for Net {
    fn send(&self, r: Request) -> Result<Response, String> {
        let a = self.sink.handle(&r);
        self.link.carry(r.body.len() + a.body.len());
        Ok(a)
    }
}

fn env<T: std::str::FromStr>(k: &str, default: T) -> T {
    std::env::var(k)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// `files` distinct files of `mb` MB under `<dir>/Bench/Capture`, made once.
fn session(dir: &Path, files: usize, mb: usize) -> PathBuf {
    let s = dir.join("Bench");
    let capture = s.join("Capture");
    std::fs::create_dir_all(&capture).unwrap();
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    for i in 0..files {
        let p = capture.join(format!("DSC{i:05}.ARW"));
        if p.metadata()
            .is_ok_and(|m| m.len() == (mb * 1_000_000) as u64)
        {
            continue;
        }
        let mut data = vec![0u8; mb * 1_000_000];
        for chunk in data.chunks_mut(8) {
            // xorshift64: incompressible, different in every file.
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            chunk.copy_from_slice(&x.to_le_bytes()[..chunk.len()]);
        }
        std::fs::write(&p, &data).unwrap();
    }
    s
}

#[test]
#[ignore = "needs LT_BENCH_DIR and several minutes"]
fn object_upload_throughput() {
    let dir = PathBuf::from(std::env::var("LT_BENCH_DIR").expect("set LT_BENCH_DIR"));
    let files = env("LT_BENCH_FILES", 200);
    let mb = env("LT_BENCH_MB", 49);
    let reps = env("LT_BENCH_REPS", 3);
    let profile = std::env::var("LT_BENCH_PROFILE").unwrap_or_else(|_| "lan".into());
    let workers: Vec<usize> = std::env::var("LT_BENCH_WORKERS")
        .unwrap_or_else(|_| "1,2,4,8".into())
        .split(',')
        .map(|w| w.trim().parse().unwrap())
        .collect();
    let src = session(&dir, files, mb);
    let mut results: BTreeMap<usize, Vec<f64>> = BTreeMap::new();
    for rep in 0..reps {
        for &w in &workers {
            let _ = std::fs::remove_dir_all(src.join(".lt"));
            let net = Arc::new(Net {
                sink: Sink::default(),
                link: Link::profile(&profile),
            });
            let cfg = ObjectStoreConfig {
                endpoint: "https://s3.bench.test".into(),
                region: "us-east-1".into(),
                bucket: "bench".into(),
                prefix: String::new(),
                path_style: true,
            };
            let creds = Credentials {
                access_key_id: "bench".into(),
                secret_access_key: "bench".into(),
            };
            let d = ObjectDestination::new(cfg, net, creds)
                .unwrap()
                .with_workers(w);
            let none = AtomicBool::new(false);
            let claimed = d.claim(&src, "bench0001", None, &none).unwrap();
            let source = SessionSource {
                snapshotter: None,
                ..SessionSource::new(&src)
            };
            let t0 = Instant::now();
            let out = d
                .archive(&source, &claimed, SystemTime::now(), &mut |_| {}, &none)
                .unwrap();
            let secs = t0.elapsed().as_secs_f64();
            assert!(out.problems.is_empty(), "{:?}", out.problems);
            let bytes = out.stats.bytes_transferred.unwrap_or(0);
            assert_eq!(out.stats.files_transferred, Some(files as u64));
            let mbs = bytes as f64 / 1e6 / secs;
            println!(
                "RUN profile={profile} rep={rep} workers={w} secs={secs:.2} bytes={bytes} mb_s={mbs:.1}"
            );
            results.entry(w).or_default().push(mbs);
        }
    }
    for (w, mut v) in results {
        v.sort_by(f64::total_cmp);
        let runs: Vec<String> = v.iter().map(|m| format!("{m:.0}")).collect();
        println!(
            "RESULT profile={profile} workers={w} median_mb_s={:.0} runs={}",
            v[v.len() / 2],
            runs.join("/")
        );
    }
}
