//! Parallel directory walk, used for non-NTFS volumes and single folders.

use crate::scan::Progress;
use crate::tree::{FlatEntry, NONE};
use rayon::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Cluster size assumed for allocated-size estimates.
const CLUSTER: u64 = 4096;

struct Dir {
    name: String,
    /// (name, length, modified Unix seconds)
    files: Vec<(String, u64, u32)>,
    dirs: Vec<Dir>,
}

pub fn scan(root: &Path, progress: &Progress) -> Result<(Vec<FlatEntry>, u64), String> {
    if !root.is_dir() {
        return Err(format!("{} is not a folder", root.display()));
    }
    let unreadable = AtomicU64::new(0);
    let tree = walk(root.to_path_buf(), String::new(), progress, &unreadable);
    if progress.cancelled() {
        return Err("Scan cancelled".into());
    }

    let mut out = Vec::new();
    flatten(tree, NONE, &mut out);
    Ok((out, unreadable.into_inner()))
}

fn walk(path: PathBuf, name: String, progress: &Progress, unreadable: &AtomicU64) -> Dir {
    let mut dir = Dir { name, files: Vec::new(), dirs: Vec::new() };
    if progress.cancelled() {
        return dir;
    }
    let rd = match fs::read_dir(&path) {
        Ok(rd) => rd,
        Err(_) => {
            unreadable.fetch_add(1, Ordering::Relaxed);
            return dir;
        }
    };
    let mut subdirs = Vec::new();
    let mut count = 0u64;
    for entry in rd.flatten() {
        count += 1;
        let Ok(ft) = entry.file_type() else { continue };
        // Symlinks and junctions point at data that lives (and is counted) elsewhere.
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if ft.is_dir() {
            subdirs.push((entry.path(), name));
        } else {
            let (len, modified) = entry
                .metadata()
                .map(|m| (m.len(), m.modified().map(unix_secs).unwrap_or(0)))
                .unwrap_or((0, 0));
            dir.files.push((name, len, modified));
        }
    }
    progress.done.fetch_add(count, Ordering::Relaxed);
    dir.dirs = subdirs
        .into_par_iter()
        .map(|(p, n)| walk(p, n, progress, unreadable))
        .collect();
    dir
}

pub fn unix_secs(t: std::time::SystemTime) -> u32 {
    t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs().min(u32::MAX as u64) as u32).unwrap_or(0)
}

fn flatten(root: Dir, parent: u32, out: &mut Vec<FlatEntry>) {
    let mut stack = vec![(root, parent)];
    while let Some((dir, parent)) = stack.pop() {
        let idx = out.len() as u32;
        out.push(FlatEntry { parent, name: dir.name, is_dir: true, size: 0, alloc: 0, modified: 0 });
        for (name, size, modified) in dir.files {
            let alloc = size.div_ceil(CLUSTER) * CLUSTER;
            out.push(FlatEntry { parent: idx, name, is_dir: false, size, alloc, modified });
        }
        for d in dir.dirs {
            stack.push((d, idx));
        }
    }
}
