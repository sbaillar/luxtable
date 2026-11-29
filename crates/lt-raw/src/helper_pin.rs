//! The helper the app checked is the helper that runs. The app hashes the installed
//! helper against the hash it pins, through one open file, and hands over that file's
//! stamp (which file, how long, when it last changed). Before every run the file at the
//! path must still carry that stamp: one that was replaced or written to since is not
//! run. A change time can't be set back, so a swapped or edited file never matches.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

/// What identifies a file and its content as last seen: the device and inode, the
/// length, and the modification and status-change times (ns since the epoch).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelperStamp {
    pub device: u64,
    pub inode: u64,
    pub size: u64,
    pub modified_ns: i64,
    pub changed_ns: i64,
}

impl HelperStamp {
    /// The stamp of the file at `path` itself (a symbolic link is not followed).
    pub fn of(path: &Path) -> std::io::Result<Self> {
        let m = fs::symlink_metadata(path)?;
        if !m.is_file() {
            return Err(std::io::Error::other("not a regular file"));
        }
        let ns = |s: i64, n: i64| s.saturating_mul(1_000_000_000).saturating_add(n);
        Ok(Self {
            device: m.dev(),
            inode: m.ino(),
            size: m.size(),
            modified_ns: ns(m.mtime(), m.mtime_nsec()),
            changed_ns: ns(m.ctime(), m.ctime_nsec()),
        })
    }
}

static PINNED: RwLock<Option<(PathBuf, HelperStamp)>> = RwLock::new(None);

/// Run the helper at a path only while its file carries this stamp (`None`: no
/// helper is pinned). Returns the pin it replaces.
pub fn pin_rawler_helper(pin: Option<(PathBuf, HelperStamp)>) -> Option<(PathBuf, HelperStamp)> {
    std::mem::replace(
        &mut *PINNED
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        pin,
    )
}

/// Whether the helper at `path` may run: it isn't pinned, or its file is still the
/// one that was checked. The error says why not.
pub(crate) fn unchanged(path: &Path) -> Result<(), String> {
    let pinned = PINNED
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    match pinned {
        Some((p, stamp)) if p == path => match HelperStamp::of(path) {
            Ok(now) if now == stamp => Ok(()),
            _ => Err(CHANGED.into()),
        },
        _ => Ok(()),
    }
}

/// Why a pinned helper whose file changed isn't run.
pub const CHANGED: &str = "its file changed since Luxtable checked it";

#[cfg(test)]
mod tests {
    use super::*;

    /// One test: the pin is process-wide.
    #[test]
    fn a_pinned_helper_runs_only_while_its_file_is_the_one_checked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("luxtable-rawler");
        fs::write(&path, b"checked").unwrap();
        let other = dir.path().join("other");
        fs::write(&other, b"checked").unwrap();
        // Not pinned: nothing is asked of it.
        assert_eq!(unchanged(&path), Ok(()));
        let stamp = HelperStamp::of(&path).unwrap();
        assert_eq!(pin_rawler_helper(Some((path.clone(), stamp))), None);
        assert_eq!(unchanged(&path), Ok(()));
        assert_eq!(
            unchanged(&other),
            Ok(()),
            "another path is not the pinned one"
        );

        // Written to in place (same file, same length): no longer the file that was checked.
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&path, b"swapped").unwrap();
        assert_eq!(unchanged(&path), Err(CHANGED.into()));
        // It is not run: asking it who it is fails before anything starts.
        let e = crate::helper::check(&path).unwrap_err().to_string();
        assert!(e.contains(CHANGED), "{e}");

        // Replaced by another file with the same bytes: another file all the same.
        let stamp = HelperStamp::of(&path).unwrap();
        pin_rawler_helper(Some((path.clone(), stamp)));
        assert_eq!(unchanged(&path), Ok(()));
        fs::rename(&other, &path).unwrap();
        assert_eq!(unchanged(&path), Err(CHANGED.into()));

        // Gone, or a link to a file: not run either.
        fs::remove_file(&path).unwrap();
        assert_eq!(unchanged(&path), Err(CHANGED.into()));
        let target = dir.path().join("target");
        fs::write(&target, b"checked").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(HelperStamp::of(&path).is_err());
        assert_eq!(unchanged(&path), Err(CHANGED.into()));

        let was = pin_rawler_helper(None);
        assert_eq!(was.map(|(p, _)| p), Some(path.clone()));
        assert_eq!(unchanged(&path), Ok(()));
    }
}
