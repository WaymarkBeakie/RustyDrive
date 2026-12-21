//! Deleting many files/folders at once (cleanup suggestions, duplicate copies).

use crate::remove::{self, DeleteStats};
use crate::safety::Rules;
use std::path::PathBuf;

pub struct BulkItem {
    pub path: PathBuf,
    pub size: u64,
    /// For a duplicate: the copy that stays. Deletion requires a byte match against it.
    pub keep: Option<PathBuf>,
}

pub struct BulkReport {
    pub removed: u64,
    pub freed: u64,
    pub failed: Vec<(PathBuf, String)>,
    pub permanent: bool,
    /// Paths that were (fully or partly) removed, for the tree refresh.
    pub touched: Vec<PathBuf>,
}

/// Deletes items in order, re-checking safety rules and verifying duplicates first.
pub fn delete(items: Vec<BulkItem>, permanent: bool, progress: &std::sync::atomic::AtomicUsize, status: &dyn Fn(&str)) -> BulkReport {
    let rules = Rules::new();
    let mut report = BulkReport { removed: 0, freed: 0, failed: Vec::new(), permanent, touched: Vec::new() };
    for item in items {
        progress.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        status(&item.path.display().to_string());
        if !item.path.exists() {
            continue; // already gone (e.g. inside a folder removed earlier in this batch)
        }
        if let Err(why) = rules.check(&item.path) {
            report.failed.push((item.path, format!("protected: {why}")));
            continue;
        }
        if let Some(keep) = &item.keep {
            match crate::dupes::verify_identical(&item.path, keep) {
                Ok(true) => {}
                Ok(false) => {
                    report.failed.push((item.path, format!("skipped: no longer identical to {}", keep.display())));
                    continue;
                }
                Err(e) => {
                    report.failed.push((item.path, format!("skipped: couldn't compare with {} ({e})", keep.display())));
                    continue;
                }
            }
        }
        let result = if permanent {
            let mut stats = DeleteStats::default();
            remove::delete_permanently(&item.path, &mut stats);
            match stats.failed.first() {
                None => Ok(()),
                Some((p, e)) => Err(format!("{} items could not be deleted, e.g. {} ({e})", stats.failed.len(), p.display())),
            }
        } else {
            remove::recycle(std::slice::from_ref(&item.path))
        };
        report.touched.push(item.path.clone());
        match result {
            Ok(()) if !item.path.exists() => {
                report.removed += 1;
                report.freed += item.size;
            }
            Ok(()) => report.failed.push((item.path, "partly removed; some files are in use".into())),
            Err(e) => report.failed.push((item.path, e)),
        }
    }
    report
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn deletes_only_verified_copies() {
        let d = std::env::temp_dir().join(format!("rustydrive_bulk_{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let (keep, copy, changed, orphan) = (d.join("keep.bin"), d.join("copy.bin"), d.join("changed.bin"), d.join("orphan.bin"));
        fs::write(&keep, &data).unwrap();
        fs::write(&copy, &data).unwrap();
        let mut other = data.clone();
        other[100_000] ^= 1;
        fs::write(&changed, &other).unwrap(); // edited after the scan: no longer a duplicate
        fs::write(&orphan, &data).unwrap();
        let gone = d.join("gone.bin"); // its kept copy no longer exists
        let items = vec![
            BulkItem { path: copy.clone(), size: 200_000, keep: Some(keep.clone()) },
            BulkItem { path: changed.clone(), size: 200_000, keep: Some(keep.clone()) },
            BulkItem { path: orphan.clone(), size: 200_000, keep: Some(gone) },
            BulkItem { path: keep.clone(), size: 200_000, keep: Some(keep.clone()) }, // same item: refused
        ];
        let r = delete(items, true, &AtomicUsize::new(0), &|_| {});
        assert!(!copy.exists(), "verified copy should be deleted");
        assert!(keep.exists() && changed.exists() && orphan.exists());
        assert_eq!(r.removed, 1);
        assert_eq!(r.failed.len(), 3, "{:?}", r.failed);
        let _ = fs::remove_dir_all(&d);
    }
}
