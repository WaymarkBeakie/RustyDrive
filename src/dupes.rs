//! Content-based duplicate finder: size -> partial BLAKE3 -> full BLAKE3.

use crate::safety::{self, Rules};
use crate::tree::{ROOT, Tree};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const PARTIAL: u64 = 16 * 1024;
const BUF: usize = 1 << 20;

/// OneDrive/cloud placeholders and offline files: reading them triggers a download.
const ATTR_OFFLINE: u32 = 0x1000;
const ATTR_RECALL_ON_OPEN: u32 = 0x4_0000;
const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;

pub type Hash = [u8; 32];

#[derive(Clone, Debug)]
pub struct Options {
    /// Files smaller than this are not reported (they are still compared inside folders).
    pub min_size: u64,
    pub folders: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { min_size: 1024 * 1024, folders: true }
    }
}

#[derive(Default)]
pub struct Progress {
    phase: Mutex<String>,
    pub done_bytes: AtomicU64,
    pub total_bytes: AtomicU64,
    pub done_files: AtomicU64,
    pub total_files: AtomicU64,
    pub cancel: AtomicBool,
}

impl Progress {
    pub fn phase(&self) -> String {
        self.phase.lock().unwrap().clone()
    }
    fn set_phase(&self, s: &str) {
        *self.phase.lock().unwrap() = s.to_string();
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

#[derive(Clone, Debug)]
pub struct Member {
    pub node: u32,
    pub path: PathBuf,
    /// Last modified, Unix seconds.
    pub modified: u32,
}

#[derive(Clone, Debug)]
pub struct Group {
    /// Size of one copy, in bytes.
    pub size: u64,
    /// Files in one copy (1 for a file group).
    pub files: u64,
    pub is_folder: bool,
    pub members: Vec<Member>,
}

impl Group {
    /// Space freed by keeping one copy.
    pub fn wasted(&self) -> u64 {
        self.size * (self.members.len().saturating_sub(1)) as u64
    }
}

#[derive(Debug, Default)]
pub struct DupResult {
    /// Duplicate folders first, then files; each sorted by wasted space.
    pub groups: Vec<Group>,
    pub hashed_files: u64,
    pub hashed_bytes: u64,
    /// Files that could not be read (in use, access denied, cloud placeholders, changed).
    pub skipped: u64,
    pub elapsed: Duration,
}

/// Searches everything below `scope` in `tree`.
pub fn find(tree: &Tree, scope: u32, opt: &Options, prog: &Progress) -> Result<DupResult, String> {
    let start = Instant::now();
    prog.set_phase("Grouping files by size");
    let excluded = excluded_nodes(tree);

    // Files (size > 0) and folders in scope, skipping system areas.
    let mut files: Vec<u32> = Vec::new();
    let mut dirs: Vec<u32> = Vec::new();
    let mut stack = vec![scope];
    while let Some(n) = stack.pop() {
        if excluded.contains(&n) {
            continue;
        }
        let node = tree.node(n);
        if node.is_dir {
            if n != scope {
                dirs.push(n);
            }
            stack.extend_from_slice(tree.children(n));
        } else if node.size > 0 {
            files.push(n);
        }
    }

    let mut by_size: HashMap<u64, Vec<u32>> = HashMap::new();
    for &f in &files {
        by_size.entry(tree.node(f).size).or_default().push(f);
    }

    // Files worth hashing for file groups: big enough, size shared with another file.
    let mut to_hash: HashSet<u32> = by_size
        .iter()
        .filter(|(s, v)| **s >= opt.min_size && v.len() > 1)
        .flat_map(|(_, v)| v.iter().copied())
        .collect();

    // Candidate folders: same total size, file count and folder count as another folder,
    // and every file inside has a size some other file shares (else it can't have a twin).
    let mut folder_candidates: Vec<u32> = Vec::new();
    if opt.folders {
        let unique_size = |f: u32| by_size.get(&tree.node(f).size).is_none_or(|v| v.len() < 2);
        let mut by_shape: HashMap<(u64, u64, u64), Vec<u32>> = HashMap::new();
        for &d in &dirs {
            let n = tree.node(d);
            if n.files > 0 && n.size >= opt.min_size {
                by_shape.entry((n.size, n.files, n.dirs)).or_default().push(d);
            }
        }
        let mut viable_cache: HashMap<u32, bool> = HashMap::new();
        for group in by_shape.into_values().filter(|g| g.len() > 1) {
            for d in group {
                if all_sizes_shared(tree, d, &unique_size, &excluded, &mut viable_cache) {
                    folder_candidates.push(d);
                }
            }
        }
        for &d in &folder_candidates {
            collect_files(tree, d, &mut to_hash);
        }
    }
    if prog.cancelled() {
        return Err("Cancelled".into());
    }

    // Stage 2: partial hashes for size groups of large files, to avoid reading them in full.
    let folder_files: HashSet<u32> = {
        let mut s = HashSet::new();
        for &d in &folder_candidates {
            collect_files(tree, d, &mut s);
        }
        s
    };
    let large: Vec<u32> = to_hash
        .iter()
        .copied()
        .filter(|f| tree.node(*f).size > PARTIAL * 4 && !folder_files.contains(f))
        .collect();
    if !large.is_empty() {
        prog.set_phase("Comparing file beginnings and ends");
        prog.total_files.store(large.len() as u64, Ordering::Relaxed);
        prog.done_files.store(0, Ordering::Relaxed);
        let partial: Vec<(u32, Option<Hash>)> = large
            .par_iter()
            .map(|&f| {
                let r = if prog.cancelled() { None } else { partial_hash(&tree.path(f), tree.node(f).size) };
                prog.done_files.fetch_add(1, Ordering::Relaxed);
                (f, r)
            })
            .collect();
        let mut groups: HashMap<(u64, Hash), Vec<u32>> = HashMap::new();
        for (f, h) in &partial {
            match h {
                Some(h) => groups.entry((tree.node(*f).size, *h)).or_default().push(*f),
                None => {
                    to_hash.remove(f);
                }
            }
        }
        for v in groups.values().filter(|v| v.len() < 2) {
            to_hash.remove(&v[0]);
        }
    }
    if prog.cancelled() {
        return Err("Cancelled".into());
    }

    // Stage 3: full content hashes.
    prog.set_phase("Hashing file contents (BLAKE3)");
    let list: Vec<u32> = to_hash.into_iter().collect();
    let total: u64 = list.iter().map(|&f| tree.node(f).size).sum();
    prog.total_bytes.store(total, Ordering::Relaxed);
    prog.done_bytes.store(0, Ordering::Relaxed);
    prog.total_files.store(list.len() as u64, Ordering::Relaxed);
    prog.done_files.store(0, Ordering::Relaxed);
    let hashed: Vec<(u32, Option<(Hash, FileId)>)> = list
        .par_iter()
        .map(|&f| {
            let r = if prog.cancelled() { None } else { full_hash(&tree.path(f), tree.node(f).size, prog) };
            prog.done_files.fetch_add(1, Ordering::Relaxed);
            (f, r)
        })
        .collect();
    if prog.cancelled() {
        return Err("Cancelled".into());
    }
    let skipped = hashed.iter().filter(|(_, h)| h.is_none()).count() as u64;
    let hashes: HashMap<u32, (Hash, FileId)> = hashed.into_iter().filter_map(|(f, h)| h.map(|h| (f, h))).collect();

    prog.set_phase("Matching");
    let member = |n: u32| Member { node: n, path: tree.path(n), modified: tree.node(n).modified };

    // Folder groups by recursive content signature.
    let mut folder_groups: Vec<Group> = Vec::new();
    let mut in_dup_folder: HashSet<u32> = HashSet::new();
    if opt.folders && !folder_candidates.is_empty() {
        let mut memo: HashMap<u32, Option<Hash>> = HashMap::new();
        let mut by_sig: HashMap<Hash, Vec<u32>> = HashMap::new();
        for &d in &folder_candidates {
            if let Some(sig) = folder_signature(tree, d, &hashes, &mut memo) {
                by_sig.entry(sig).or_default().push(d);
            }
        }
        let mut groups: Vec<Vec<u32>> = by_sig.into_values().filter(|v| v.len() > 1).collect();
        // Largest first (and outer before inner at equal size), so a duplicate folder is seen
        // before the duplicates nested inside it.
        groups.sort_by_key(|g| (std::cmp::Reverse(tree.node(g[0]).size), tree.ancestry(g[0]).len()));
        let under_dup = |n: u32, set: &HashSet<u32>| {
            let mut cur = tree.node(n).parent;
            while cur != crate::tree::NONE {
                if set.contains(&cur) {
                    return true;
                }
                if cur == ROOT {
                    break;
                }
                cur = tree.node(cur).parent;
            }
            false
        };
        for g in groups {
            // Every copy lies inside an already-reported duplicate folder: nothing new.
            let implied = g.iter().all(|&d| under_dup(d, &in_dup_folder));
            for &d in &g {
                in_dup_folder.insert(d);
            }
            if implied {
                continue;
            }
            let n = tree.node(g[0]);
            folder_groups.push(Group {
                size: n.size,
                files: n.files,
                is_folder: true,
                members: g.into_iter().map(member).collect(),
            });
        }
    }

    // File groups by (size, hash), collapsing hard links.
    let mut by_hash: HashMap<(u64, Hash), Vec<u32>> = HashMap::new();
    for (&f, (h, _)) in &hashes {
        let size = tree.node(f).size;
        if size >= opt.min_size {
            by_hash.entry((size, *h)).or_default().push(f);
        }
    }
    let inside_dup_folder = |n: u32| {
        let mut cur = tree.node(n).parent;
        while cur != crate::tree::NONE {
            if in_dup_folder.contains(&cur) {
                return true;
            }
            if cur == ROOT {
                break;
            }
            cur = tree.node(cur).parent;
        }
        false
    };
    let mut file_groups: Vec<Group> = Vec::new();
    for ((size, _), mut v) in by_hash {
        let mut seen: HashSet<FileId> = HashSet::new();
        v.retain(|f| seen.insert(hashes[f].1));
        if v.len() < 2 || v.iter().all(|&f| inside_dup_folder(f)) {
            continue;
        }
        v.sort_unstable();
        file_groups.push(Group { size, files: 1, is_folder: false, members: v.into_iter().map(member).collect() });
    }

    folder_groups.sort_by_key(|g| std::cmp::Reverse(g.wasted()));
    file_groups.sort_by_key(|g| std::cmp::Reverse(g.wasted()));
    let mut groups = folder_groups;
    groups.extend(file_groups);
    Ok(DupResult {
        groups,
        hashed_files: hashes.len() as u64,
        hashed_bytes: prog.done_bytes.load(Ordering::Relaxed),
        skipped,
        elapsed: start.elapsed(),
    })
}

/// Nodes of system areas that are never searched (they can't be removed anyway).
fn excluded_nodes(tree: &Tree) -> HashSet<u32> {
    let mut out = HashSet::new();
    for p in Rules::new().sealed_paths() {
        if let Some(n) = tree.find(Path::new(&p)) {
            out.insert(n);
        }
    }
    for c in tree.children(ROOT) {
        let name = tree.name(*c).to_lowercase();
        if name.starts_with('$') || name == "system volume information" {
            out.insert(*c);
        }
    }
    out
}

fn collect_files(tree: &Tree, d: u32, out: &mut HashSet<u32>) {
    let mut stack = vec![d];
    while let Some(n) = stack.pop() {
        let node = tree.node(n);
        if node.is_dir {
            stack.extend_from_slice(tree.children(n));
        } else if node.size > 0 {
            out.insert(n);
        }
    }
}

fn all_sizes_shared(
    tree: &Tree,
    d: u32,
    unique: &dyn Fn(u32) -> bool,
    excluded: &HashSet<u32>,
    cache: &mut HashMap<u32, bool>,
) -> bool {
    if let Some(&v) = cache.get(&d) {
        return v;
    }
    let mut ok = !excluded.contains(&d);
    if ok {
        for &c in tree.children(d) {
            let n = tree.node(c);
            let child_ok = if n.is_dir { all_sizes_shared(tree, c, unique, excluded, cache) } else { n.size == 0 || !unique(c) };
            if !child_ok {
                ok = false;
                break;
            }
        }
    }
    cache.insert(d, ok);
    ok
}

/// Hash of a folder's names and contents, recursively. None if any file couldn't be read.
fn folder_signature(
    tree: &Tree,
    d: u32,
    hashes: &HashMap<u32, (Hash, FileId)>,
    memo: &mut HashMap<u32, Option<Hash>>,
) -> Option<Hash> {
    if let Some(v) = memo.get(&d) {
        return *v;
    }
    let mut entries: Vec<(String, u8, u64, Hash)> = Vec::new();
    let mut ok = true;
    for &c in tree.children(d) {
        let n = tree.node(c);
        let name = tree.name(c).to_lowercase();
        if n.is_dir {
            match folder_signature(tree, c, hashes, memo) {
                Some(h) => entries.push((name, 1, n.size, h)),
                None => {
                    ok = false;
                    break;
                }
            }
        } else if n.size == 0 {
            entries.push((name, 0, 0, [0; 32]));
        } else {
            match hashes.get(&c) {
                Some((h, _)) => entries.push((name, 0, n.size, *h)),
                None => {
                    ok = false;
                    break;
                }
            }
        }
    }
    let sig = ok.then(|| {
        entries.sort();
        let mut h = blake3::Hasher::new();
        for (name, kind, size, hash) in &entries {
            h.update(name.as_bytes());
            h.update(&[0, *kind]);
            h.update(&size.to_le_bytes());
            h.update(hash);
        }
        *h.finalize().as_bytes()
    });
    memo.insert(d, sig);
    sig
}

/// (volume serial, file index): identifies the file itself, so hard links can be recognised.
type FileId = (u32, u64);

fn open_for_read(path: &Path, expected_size: u64) -> Option<File> {
    let md = std::fs::metadata(path).ok()?;
    let attrs = md.file_attributes();
    if attrs & (ATTR_OFFLINE | ATTR_RECALL_ON_OPEN | ATTR_RECALL_ON_DATA_ACCESS) != 0 {
        return None; // cloud placeholder: reading would download it
    }
    if md.len() != expected_size {
        return None; // changed since the scan
    }
    // Share everything so files open in other programs can usually still be read.
    OpenOptions::new().read(true).share_mode(7).open(path).ok()
}

fn file_id(f: &File) -> FileId {
    use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) };
    if ok == 0 {
        // Unknown: make it unique so it is never mistaken for a hard link.
        return (u32::MAX, f.as_raw_handle() as u64);
    }
    (info.dwVolumeSerialNumber, ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64)
}

fn partial_hash(path: &Path, size: u64) -> Option<Hash> {
    let mut f = open_for_read(path, size)?;
    let mut buf = vec![0u8; PARTIAL as usize];
    let mut h = blake3::Hasher::new();
    f.read_exact(&mut buf).ok()?;
    h.update(&buf);
    f.seek(SeekFrom::Start(size - PARTIAL)).ok()?;
    f.read_exact(&mut buf).ok()?;
    h.update(&buf);
    Some(*h.finalize().as_bytes())
}

fn full_hash(path: &Path, size: u64, prog: &Progress) -> Option<(Hash, FileId)> {
    let mut f = open_for_read(path, size)?;
    let id = file_id(&f);
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; BUF];
    let mut total = 0u64;
    loop {
        if prog.cancelled() {
            return None;
        }
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        total += n as u64;
        prog.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
    }
    (total == size).then(|| (*h.finalize().as_bytes(), id))
}

/// Byte-for-byte comparison of two files or folder trees.
pub fn verify_identical(a: &Path, b: &Path) -> Result<bool, String> {
    if safety::norm(a) == safety::norm(b) {
        return Err("both paths are the same item".into());
    }
    let (ma, mb) = (std::fs::symlink_metadata(a).map_err(|e| e.to_string())?, std::fs::symlink_metadata(b).map_err(|e| e.to_string())?);
    if ma.is_dir() != mb.is_dir() {
        return Ok(false);
    }
    if ma.is_dir() {
        let list = |p: &Path| -> Result<Vec<(String, PathBuf)>, String> {
            let mut v: Vec<(String, PathBuf)> = std::fs::read_dir(p)
                .map_err(|e| e.to_string())?
                .flatten()
                .map(|e| (e.file_name().to_string_lossy().to_lowercase(), e.path()))
                .collect();
            v.sort();
            Ok(v)
        };
        let (la, lb) = (list(a)?, list(b)?);
        if la.len() != lb.len() {
            return Ok(false);
        }
        for ((na, pa), (nb, pb)) in la.iter().zip(lb.iter()) {
            if na != nb || !verify_identical(pa, pb)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if ma.len() != mb.len() {
        return Ok(false);
    }
    let open = |p: &Path| OpenOptions::new().read(true).share_mode(7).open(p).map_err(|e| e.to_string());
    let (mut fa, mut fb) = (open(a)?, open(b)?);
    if file_id(&fa) == file_id(&fb) {
        return Err("both paths are the same file (hard link)".into());
    }
    let mut ba = vec![0u8; BUF];
    let mut bb = vec![0u8; BUF];
    loop {
        let n = read_full(&mut fa, &mut ba)?;
        let m = read_full(&mut fb, &mut bb)?;
        if n != m || ba[..n] != bb[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

fn read_full(f: &mut File, buf: &mut [u8]) -> Result<usize, String> {
    let mut got = 0;
    while got < buf.len() {
        match f.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(got)
}

/// Picks which member of a group to keep under a strategy; the rest are the deletable copies.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Keep {
    Oldest,
    Newest,
    ShortestPath,
    LongestPath,
}

/// Reason a copy shouldn't be auto-marked (it belongs to installed software).
pub fn fragile(path: &Path) -> Option<&'static str> {
    let p = format!("{}\\", safety::norm(path));
    const RULES: &[(&str, &str)] = &[
        ("\\site-packages\\", "part of a Python environment"),
        ("\\.venv", "part of a Python environment"),
        ("\\venv\\", "part of a Python environment"),
        ("\\node_modules\\", "part of a Node project's packages"),
        ("\\program files", "part of an installed program"),
        ("\\programdata\\", "used by installed programs"),
        ("\\appdata\\", "app data used by a program"),
        ("\\steamapps\\", "part of a game install"),
        ("\\epic games\\", "part of a game install"),
        ("\\windows\\", "part of Windows"),
        ("\\.git\\", "inside a git repository's internals"),
        ("\\models--", "part of a downloaded model (Hugging Face cache)"),
        ("\\huggingface\\", "part of a downloaded model (Hugging Face cache)"),
        ("\\.cargo\\", "used by Rust tooling"),
        ("\\.rustup\\", "used by Rust tooling"),
        ("\\.vscode\\", "part of an editor extension"),
        ("\\engine\\binaries\\", "part of an engine or game build"),
    ];
    RULES.iter().find(|(pat, _)| p.contains(pat)).map(|(_, why)| *why)
}

pub fn keeper(g: &Group, k: Keep) -> usize {
    let idx = 0..g.members.len();
    let m = &g.members;
    match k {
        Keep::Oldest => idx.min_by_key(|&i| (m[i].modified.max(1), m[i].path.as_os_str().len())),
        Keep::Newest => idx.max_by_key(|&i| (m[i].modified, std::cmp::Reverse(m[i].path.as_os_str().len()))),
        Keep::ShortestPath => idx.min_by_key(|&i| (m[i].path.as_os_str().len(), m[i].modified)),
        Keep::LongestPath => idx.max_by_key(|&i| (m[i].path.as_os_str().len(), std::cmp::Reverse(m[i].modified))),
    }
    .unwrap_or(0)
}

/// Total wasted space across groups, by the metric the scan sorted on.
pub fn total_wasted(groups: &[Group]) -> u64 {
    groups.iter().map(|g| g.wasted()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan;
    use std::fs;

    fn sandbox(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("disk_sweep_dupes_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn bytes(seed: u8, len: usize) -> Vec<u8> {
        (0..len).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
    }

    #[test]
    fn finds_true_duplicates_only() {
        let d = sandbox("files");
        let big = bytes(1, 300_000);
        fs::write(d.join("a.bin"), &big).unwrap();
        fs::create_dir(d.join("sub")).unwrap();
        fs::write(d.join("sub").join("a copy.bin"), &big).unwrap();
        // Same size, same start and end, different middle byte: NOT a duplicate.
        let mut near = big.clone();
        near[150_000] ^= 0xFF;
        fs::write(d.join("near.bin"), &near).unwrap();
        // Same size, different content.
        fs::write(d.join("other.bin"), bytes(9, 300_000)).unwrap();
        // Hard link to a.bin: the same file, not a duplicate.
        fs::hard_link(d.join("a.bin"), d.join("link.bin")).unwrap();

        // Duplicate folders with different folder names.
        for name in ["Photos", "Photos - Copy"] {
            let p = d.join(name);
            fs::create_dir_all(p.join("2024")).unwrap();
            fs::write(p.join("img1.jpg"), bytes(3, 120_000)).unwrap();
            fs::write(p.join("2024").join("img2.jpg"), bytes(4, 90_000)).unwrap();
            fs::write(p.join("tiny.txt"), b"x").unwrap();
        }
        // Same shape as Photos but one file differs: not a duplicate folder.
        let p = d.join("Photos - Edited");
        fs::create_dir_all(p.join("2024")).unwrap();
        fs::write(p.join("img1.jpg"), bytes(3, 120_000)).unwrap();
        fs::write(p.join("2024").join("img2.jpg"), bytes(5, 90_000)).unwrap();
        fs::write(p.join("tiny.txt"), b"x").unwrap();

        // Duplicate folders whose only content is one subfolder: reported once, not twice.
        for name in ["BuildA", "BuildB"] {
            let p = d.join(name).join("Binaries").join("Win64");
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("game.exe"), bytes(7, 150_000)).unwrap();
        }

        let r = scan::scan_folder(&d, &scan::Progress::default()).unwrap();
        let res = find(&r.tree, ROOT, &Options { min_size: 50_000, folders: true }, &Progress::default()).unwrap();
        let names = |g: &Group| {
            let mut v: Vec<String> = g.members.iter().map(|m| m.path.strip_prefix(&d).unwrap().display().to_string()).collect();
            v.sort();
            v
        };
        let folder_groups: Vec<_> = res.groups.iter().filter(|g| g.is_folder).collect();
        let file_groups: Vec<_> = res.groups.iter().filter(|g| !g.is_folder).collect();
        assert_eq!(folder_groups.len(), 2, "{:#?}", res.groups);
        assert!(folder_groups.iter().any(|g| names(g) == vec!["BuildA", "BuildB"]));
        assert!(folder_groups.iter().any(|g| names(g) == vec!["Photos", "Photos - Copy"]));
        // link.bin is a hard link of a.bin, so it collapses into the same group.
        let ab: Vec<_> = file_groups.iter().filter(|g| g.size == 300_000).collect();
        assert_eq!(ab.len(), 1, "{:#?}", file_groups);
        assert_eq!(ab[0].members.len(), 2);
        assert!(names(ab[0]).contains(&"sub\\a copy.bin".to_string()));
        assert!(!names(ab[0]).iter().any(|n| n == "near.bin" || n == "other.bin"));

        // Byte-for-byte verification.
        assert!(verify_identical(&d.join("a.bin"), &d.join("sub").join("a copy.bin")).unwrap());
        assert!(!verify_identical(&d.join("a.bin"), &d.join("near.bin")).unwrap());
        assert!(verify_identical(&d.join("Photos"), &d.join("Photos - Copy")).unwrap());
        assert!(!verify_identical(&d.join("Photos"), &d.join("Photos - Edited")).unwrap());
        assert!(verify_identical(&d.join("a.bin"), &d.join("link.bin")).is_err());
        assert!(fragile(Path::new(r"D:\x\.venv\Lib\site-packages\torch\lib\a.dll")).is_some());
        assert!(fragile(Path::new(r"C:\Program Files\App\a.dll")).is_some());
        assert!(fragile(Path::new(r"D:\Photos\2024\img.jpg")).is_none());
        let _ = fs::remove_dir_all(&d);
    }
}
