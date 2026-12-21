//! Scan entry points, shared progress state, and the choice between MFT and directory walk.

use crate::tree::{ScanSource, Tree};
use crate::{drives, mft, walk};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

#[derive(Default)]
pub struct Progress {
    /// Items processed so far (MFT records or directory entries).
    pub done: AtomicU64,
    /// Known total, or 0 when unknown (directory walk).
    pub total: AtomicU64,
    pub cancel: AtomicBool,
    phase: Mutex<String>,
}

impl Progress {
    pub fn set_phase(&self, s: impl Into<String>) {
        *self.phase.lock().unwrap() = s.into();
    }

    pub fn phase(&self) -> String {
        self.phase.lock().unwrap().clone()
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

pub struct ScanResult {
    pub tree: Tree,
    /// Set when the fast MFT path was wanted but could not be used.
    pub fallback_reason: Option<String>,
}

/// Scans a whole volume such as `C:\`. NTFS volumes are read through the MFT; anything else,
/// or an MFT read that fails, falls back to walking directories.
pub fn scan_volume(root: &str, progress: &Progress) -> Result<ScanResult, String> {
    let start = Instant::now();
    let root_path = PathBuf::from(root);
    let fs = drives::filesystem(root).unwrap_or_default();
    let fallback_reason;

    if fs.eq_ignore_ascii_case("NTFS") {
        progress.set_phase("Reading NTFS Master File Table");
        match mft::scan(root, progress) {
            Ok(entries) => {
                progress.set_phase("Building tree");
                let mut tree = Tree::build(entries, root_path, ScanSource::Mft, false);
                tree.scan_time = start.elapsed();
                return Ok(ScanResult { tree, fallback_reason: None });
            }
            Err(e) if progress.cancelled() => return Err(e),
            Err(e) => {
                fallback_reason = Some(format!("MFT read failed ({e}); used a directory walk"));
                progress.done.store(0, Ordering::Relaxed);
                progress.total.store(0, Ordering::Relaxed);
            }
        }
    } else {
        fallback_reason = Some(format!(
            "{} is not NTFS, so it was scanned with a slower directory walk",
            if fs.is_empty() { "This drive".to_string() } else { format!("{fs} volume") }
        ));
    }

    let mut result = scan_folder(&root_path, progress)?;
    result.fallback_reason = fallback_reason;
    result.tree.scan_time = start.elapsed();
    Ok(result)
}

/// Scans one folder (and everything below it) by walking directories.
pub fn scan_folder(path: &Path, progress: &Progress) -> Result<ScanResult, String> {
    let start = Instant::now();
    progress.set_phase(format!("Scanning {}", path.display()));
    let (entries, unreadable) = walk::scan(path, progress)?;
    progress.set_phase("Building tree");
    let mut tree = Tree::build(entries, path.to_path_buf(), ScanSource::Walk, true);
    tree.unreadable = unreadable;
    tree.scan_time = start.elapsed();
    Ok(ScanResult { tree, fallback_reason: None })
}
