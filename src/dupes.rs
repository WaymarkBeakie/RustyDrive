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
    /// Why this copy must not be removed automatically (part of a program or project).
    pub protected: Option<&'static str>,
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
    let mut project_memo: HashMap<u32, bool> = HashMap::new();
    let mut member = |n: u32| {
        let path = tree.path(n);
        let installer = downloaded_installer(tree, n);
        let protected = fragile(&path)
            .or_else(|| in_hidden_folder(&path).then_some("inside a hidden folder used by a program"))
            .or_else(|| in_project(tree, n, &mut project_memo).then_some("part of a code or game project"))
            .or_else(|| next_to_program(tree, n).then_some("next to a program's files, which may need it"))
            .or_else(|| (!installer && !personal(tree, n)).then_some("a program or data file, not a photo, video, song, document or archive"));
        Member { node: n, path, modified: tree.node(n).modified, protected }
    };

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
                members: g.into_iter().map(&mut member).collect(),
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
        file_groups.push(Group { size, files: 1, is_folder: false, members: v.into_iter().map(&mut member).collect() });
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
    /// Best guess at the original: see [`keep_score`].
    Smart,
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

/// Files that mark a folder as a project; copies inside one may be needed by it.
const PROJECT_MARKERS: &[&str] = &[
    ".git", "cargo.toml", "package.json", "pyproject.toml", "requirements.txt", "cmakelists.txt", "makefile",
    "build.gradle", "pom.xml", "go.mod", ".godot", "project.godot", "assets", "projectsettings",
];
const PROJECT_EXTS: &[&str] = &[".uproject", ".uplugin", ".sln", ".csproj", ".vcxproj", ".xcodeproj", ".blend1"];

/// Whether some folder above `n` looks like a software or game project.
fn in_project(tree: &Tree, n: u32, memo: &mut HashMap<u32, bool>) -> bool {
    let mut cur = tree.node(n).parent;
    let mut seen = Vec::new();
    let mut result = false;
    while cur != crate::tree::NONE {
        if let Some(&v) = memo.get(&cur) {
            result = v;
            break;
        }
        seen.push(cur);
        let is_project = tree.children(cur).iter().any(|&c| {
            let name = tree.name(c).to_ascii_lowercase();
            // Unity projects have both Assets and ProjectSettings; "assets" alone is too common.
            (PROJECT_MARKERS.contains(&name.as_str()) && name != "assets" && name != "projectsettings")
                || PROJECT_EXTS.iter().any(|e| name.ends_with(e))
        }) || (tree.children(cur).iter().any(|&c| tree.name(c).eq_ignore_ascii_case("assets"))
            && tree.children(cur).iter().any(|&c| tree.name(c).eq_ignore_ascii_case("projectsettings")));
        if is_project {
            result = true;
            break;
        }
        if cur == ROOT {
            break;
        }
        cur = tree.node(cur).parent;
    }
    for s in seen {
        memo.insert(s, result);
    }
    result
}

/// Folders like `.cache` or `.uvcache` belong to tools, which expect their files to stay put.
fn in_hidden_folder(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
}

/// A file in the same folder as an .exe or .dll is probably loaded by it (e.g. python313.zip).
/// Downloads doesn't count: the .exe files there are installers, not installed programs.
fn next_to_program(tree: &Tree, n: u32) -> bool {
    let parent = tree.node(n).parent;
    parent != crate::tree::NONE
        && !tree.name(parent).eq_ignore_ascii_case("downloads")
        && tree.children(parent).iter().any(|&c| {
            let name = tree.name(c).to_ascii_lowercase();
            !tree.node(c).is_dir && (name.ends_with(".exe") || name.ends_with(".dll"))
        })
}

/// A setup file saved straight into Downloads: a second copy of it is just clutter.
fn downloaded_installer(tree: &Tree, n: u32) -> bool {
    let parent = tree.node(n).parent;
    let name = tree.name(n).to_ascii_lowercase();
    !tree.node(n).is_dir
        && parent != crate::tree::NONE
        && tree.name(parent).eq_ignore_ascii_case("downloads")
        && [".exe", ".msi", ".msix", ".msixbundle", ".appx"].iter().any(|e| name.ends_with(e))
}

fn personal_file(name: &str) -> bool {
    use crate::kind::Kind;
    matches!(Kind::classify(name, false), Kind::Video | Kind::Image | Kind::Audio | Kind::Archive | Kind::Document)
        || name.to_ascii_lowercase().ends_with(".iso")
}

/// Whether a node is the user's own media or documents: the only things removed without asking.
/// A folder counts when everything in it is; a stray readme or cover image is fine.
fn personal(tree: &Tree, n: u32) -> bool {
    if !tree.node(n).is_dir {
        return personal_file(tree.name(n));
    }
    let mut stack = vec![n];
    while let Some(cur) = stack.pop() {
        for &c in tree.children(cur) {
            if tree.node(c).is_dir {
                stack.push(c);
            } else if !personal_file(tree.name(c)) && !is_harmless_extra(tree.name(c)) {
                return false;
            }
        }
    }
    true
}

fn is_harmless_extra(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["desktop.ini", "thumbs.db", ".ds_store"].contains(&n.as_str()) || [".nfo", ".url", ".cue", ".m3u", ".lrc", ".srt", ".txt", ".md"].iter().any(|e| n.ends_with(e))
}

fn looks_like_copy(name: &str) -> bool {
    let n = name.to_lowercase();
    let stem = n.rsplit_once('.').map(|(s, _)| s).unwrap_or(&n);
    stem.ends_with(" - copy")
        || stem.contains(" - copy (")
        || stem.starts_with("copy of ")
        || stem.ends_with(" copy")
        || stem.ends_with("_copy")
        || stem.ends_with("(copy)")
        || (stem.ends_with(')') && stem.rsplit_once(" (").is_some_and(|(_, d)| {
            let d = d.trim_end_matches(')');
            (1..=2).contains(&d.len()) && d.chars().all(|c| c.is_ascii_digit())
        }))
}

/// Higher = more likely the copy worth keeping.
pub fn keep_score(m: &Member) -> i32 {
    let p = format!("{}\\", safety::norm(&m.path));
    let name = m.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let mut score = 0;
    if m.protected.is_some() {
        score += 10_000; // never the one to go
    }
    if looks_like_copy(&name) {
        score -= 200;
    }
    for (pat, pts) in [
        ("\\$recycle.bin\\", -150),
        ("\\temp\\", -80),
        ("\\downloads\\", -60),
        ("\\backup", -40),
        ("\\old\\", -40),
        ("\\archive", -30),
        ("\\desktop\\", -15),
        ("\\documents\\", 40),
        ("\\pictures\\", 40),
        ("\\music\\", 40),
        ("\\videos\\", 40),
    ] {
        if p.contains(pat) {
            score += pts;
        }
    }
    score - 3 * m.path.components().count() as i32
}

pub fn keeper(g: &Group, k: Keep) -> usize {
    let idx = 0..g.members.len();
    let m = &g.members;
    match k {
        Keep::Smart => idx.max_by_key(|&i| (keep_score(&m[i]), std::cmp::Reverse(m[i].modified.max(1)), std::cmp::Reverse(m[i].path.as_os_str().len()))),
        Keep::Oldest => idx.min_by_key(|&i| (m[i].modified.max(1), m[i].path.as_os_str().len())),
        Keep::Newest => idx.max_by_key(|&i| (m[i].modified, std::cmp::Reverse(m[i].path.as_os_str().len()))),
        Keep::ShortestPath => idx.min_by_key(|&i| (m[i].path.as_os_str().len(), m[i].modified)),
        Keep::LongestPath => idx.max_by_key(|&i| (m[i].path.as_os_str().len(), std::cmp::Reverse(m[i].modified))),
    }
    .unwrap_or(0)
}

/// Whether the extra copies can be removed without asking. False when every copy sits inside
/// one collection (a sample pack that ships the same loop in two folders), unless one is
/// plainly named as a copy or sits in Downloads/Temp.
pub fn auto_safe(g: &Group) -> bool {
    let name = |m: &Member| m.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if g.members.iter().any(|m| looks_like_copy(&name(m))) {
        return true;
    }
    if g.members.iter().any(|m| {
        let p = format!("{}\\", safety::norm(&m.path));
        ["\\downloads\\", "\\temp\\", "\\$recycle.bin\\"].iter().any(|x| p.contains(x))
    }) {
        return true;
    }
    let comps: Vec<Vec<String>> = g
        .members
        .iter()
        .map(|m| m.path.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect())
        .collect();
    let common = (0..comps[0].len()).take_while(|&i| comps.iter().all(|c| c.get(i) == comps[0].get(i))).count();
    // e.g. ["d:", "\\", "music"]: one folder below the drive is broad enough.
    if common <= 3 {
        return true;
    }
    let last = comps[0][common - 1].as_str();
    const LIBRARIES: &[&str] = &["downloads", "documents", "pictures", "music", "videos", "desktop", "onedrive"];
    LIBRARIES.contains(&last) || (common == 4 && comps[0][2] == "users")
}

/// Plain-language reason the smart pick kept member `k` over the others.
pub fn keep_reason(g: &Group, k: usize) -> &'static str {
    let kept = &g.members[k];
    let others = g.members.iter().enumerate().filter(|(i, _)| *i != k).map(|(_, m)| m);
    let name = |m: &Member| m.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if kept.protected.is_some() {
        "it is used by a program or project"
    } else if others.clone().any(|m| looks_like_copy(&name(m))) && !looks_like_copy(&name(kept)) {
        "it has the original name; the others are named like copies"
    } else if others.clone().any(|m| keep_score(m) < keep_score(kept) - 20) {
        "it is in a better place (not Downloads, Temp or a backup folder)"
    } else if others.clone().any(|m| m.path.components().count() > kept.path.components().count()) {
        "it has the shortest path"
    } else {
        "it is the oldest copy"
    }
}

/// Whether `p` is `scope` itself or lies inside it.
pub fn in_scope(p: &Path, scope: &Path) -> bool {
    let (p, s) = (safety::norm(p), safety::norm(scope));
    p == s || p.strip_prefix(s.as_str()).is_some_and(|rest| rest.starts_with('\\') || s.ends_with('\\'))
}

/// Which copies of `g` to remove: every copy but the best one, except copies used by
/// programs or projects. With a scope, only the copies inside it, so the best copy is never
/// removed just because it sits in the chosen folder.
pub fn plan(g: &Group, scope: Option<&Path>, keep: Keep) -> Vec<bool> {
    if keep == Keep::Smart && !auto_safe(g) {
        return vec![false; g.members.len()];
    }
    let k = keeper(g, keep);
    (0..g.members.len())
        .map(|i| i != k && g.members[i].protected.is_none() && scope.is_none_or(|s| in_scope(&g.members[i].path, s)))
        .collect()
}

/// One bar of the "where are the duplicates" view: a folder (or a duplicate item itself)
/// directly below the folder being looked at.
#[derive(Clone, Debug)]
pub struct Spot {
    pub path: PathBuf,
    /// A duplicate item itself rather than a folder holding some.
    pub is_item: bool,
    /// The item is a whole duplicate folder (only meaningful with `is_item`).
    pub is_folder: bool,
    /// Space freed by the one-click cleanup limited to this folder.
    pub removable: u64,
    /// Extra copies here that are left alone (programs, projects, kept together on purpose).
    pub left: u64,
    pub copies: u64,
}

/// Groups the extra copies below `under` (or by drive, for None) by the folder they are in.
/// Largest first.
pub fn breakdown(groups: &[Group], under: Option<&Path>, keep: Keep) -> Vec<Spot> {
    let depth = under.map(|u| u.components().count()).unwrap_or(1);
    let mut spots: HashMap<String, Spot> = HashMap::new();
    for g in groups {
        let mut buckets: HashMap<String, (PathBuf, bool, usize)> = HashMap::new();
        for m in &g.members {
            if under.is_some_and(|u| !in_scope(&m.path, u)) {
                continue;
            }
            let comps: Vec<_> = m.path.components().collect();
            // A drive is "C:" plus the root "\".
            let take = if under.is_none() { 2 } else { depth + 1 };
            if comps.len() < take {
                continue; // the folder being looked at is itself a copy
            }
            let key_path: PathBuf = comps[..take].iter().collect();
            let e = buckets.entry(safety::norm(&key_path)).or_insert((key_path, comps.len() == take, 0));
            e.2 += 1;
        }
        let k = keeper(g, keep);
        for (key, (path, is_item, n)) in buckets {
            let marks = plan(g, Some(&path), keep);
            let removable = marks.iter().filter(|x| **x).count();
            let extra = n - in_scope(&g.members[k].path, &path) as usize;
            if extra == 0 {
                continue;
            }
            let s = spots.entry(key).or_insert(Spot { path, is_item, is_folder: g.is_folder, removable: 0, left: 0, copies: 0 });
            s.removable += removable as u64 * g.size;
            s.left += extra.saturating_sub(removable) as u64 * g.size;
            s.copies += extra as u64;
        }
    }
    let mut v: Vec<Spot> = spots.into_values().collect();
    v.sort_by_key(|s| std::cmp::Reverse(s.removable + s.left));
    v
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
        let d = std::env::temp_dir().join(format!("rustydrive_dupes_{name}_{}", std::process::id()));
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

        // Downloads full of installers: its copies are still the ones to remove.
        fs::create_dir_all(d.join("Downloads")).unwrap();
        fs::create_dir_all(d.join("Pictures")).unwrap();
        fs::write(d.join("Downloads").join("setup.exe"), bytes(20, 70_000)).unwrap();
        fs::write(d.join("Downloads").join("setup (1).exe"), bytes(20, 70_000)).unwrap();
        fs::write(d.join("Downloads").join("beach.jpg"), bytes(21, 80_000)).unwrap();
        fs::write(d.join("Pictures").join("beach.jpg"), bytes(21, 80_000)).unwrap();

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

        let beach = file_groups.iter().find(|g| g.size == 80_000).unwrap();
        // The sandbox lives in AppData\Temp, so only check that the installers don't protect it.
        let near_exe = |g: &Group| g.members.iter().any(|m| m.protected.is_some_and(|w| w.contains("next to")));
        assert!(!near_exe(beach), "{beach:#?}");
        assert!(beach.members[keeper(beach, Keep::Smart)].path.starts_with(d.join("Pictures")));
        let setup = file_groups.iter().find(|g| g.size == 70_000).unwrap();
        assert!(!near_exe(setup) && !setup.members.iter().any(|m| m.protected.is_some_and(|w| w.contains("program or data"))), "{setup:#?}");

        // Byte-for-byte verification.
        assert!(verify_identical(&d.join("a.bin"), &d.join("sub").join("a copy.bin")).unwrap());
        assert!(!verify_identical(&d.join("a.bin"), &d.join("near.bin")).unwrap());
        assert!(verify_identical(&d.join("Photos"), &d.join("Photos - Copy")).unwrap());
        assert!(!verify_identical(&d.join("Photos"), &d.join("Photos - Edited")).unwrap());
        assert!(verify_identical(&d.join("a.bin"), &d.join("link.bin")).is_err());
        assert!(fragile(Path::new(r"D:\x\.venv\Lib\site-packages\torch\lib\a.dll")).is_some());
        assert!(fragile(Path::new(r"C:\Program Files\App\a.dll")).is_some());
        assert!(fragile(Path::new(r"D:\Photos\2024\img.jpg")).is_none());

        // Smart pick: the original name wins over "copy"-named files and Downloads.
        let mem = |p: &str| Member { node: 0, path: PathBuf::from(p), modified: 100, protected: None };
        let g = Group {
            size: 1,
            files: 1,
            is_folder: false,
            members: vec![
                mem(r"C:\Users\dad\Downloads\holiday.jpg"),
                mem(r"C:\Users\dad\Pictures\Trip\holiday - Copy.jpg"),
                mem(r"C:\Users\dad\Pictures\Trip\holiday.jpg"),
                mem(r"C:\Users\dad\Pictures\Trip\holiday (2).jpg"),
            ],
        };
        assert_eq!(keeper(&g, Keep::Smart), 2);
        assert!(looks_like_copy("report (1).pdf") && !looks_like_copy("Song (Live).mp3") && !looks_like_copy("Tax (2024).pdf"));
        assert!(personal_file("holiday.JPG") && personal_file("song.flac") && personal_file("Win11.iso"));
        assert!(!personal_file("cudnn64_9.dll") && !personal_file("talker.onnx.data") && !personal_file("model.ckpt"));
        assert!(in_hidden_folder(Path::new(r"D:\VoiceLab\.uvcache\archive-v0\x\torch")));
        assert!(!in_hidden_folder(Path::new(r"D:\Photos\2024")));
        assert!(auto_safe(&g));
        let pack = Group {
            members: vec![mem(r"D:\Sounds\BossPack\Easy\V1\loop.wav"), mem(r"D:\Sounds\BossPack\Easy\V2\loop.wav")],
            ..g.clone()
        };
        assert!(!auto_safe(&pack));
        let spread = Group { members: vec![mem(r"C:\Users\dad\Pictures\a.jpg"), mem(r"C:\Users\dad\Documents\Old\a.jpg")], ..g.clone() };
        assert!(auto_safe(&spread));

        // Limiting the cleanup to one folder.
        let dl = Path::new(r"C:\Users\dad\Downloads");
        assert!(in_scope(Path::new(r"C:\Users\dad\Downloads\a.jpg"), dl) && in_scope(dl, dl));
        assert!(!in_scope(Path::new(r"C:\Users\dad\Downloads2\a.jpg"), dl));
        assert!(in_scope(Path::new(r"C:\a.jpg"), Path::new(r"C:\")));
        // Copies elsewhere: the one in Downloads goes, the rest stay.
        assert_eq!(plan(&g, Some(dl), Keep::Smart), vec![true, false, false, false]);
        // The best copy is never removed because it is in the chosen folder.
        assert_eq!(plan(&g, Some(Path::new(r"C:\Users\dad\Pictures")), Keep::Smart), vec![false, true, false, true]);
        // Both copies in Downloads: one is kept.
        let both = Group { members: vec![mem(r"C:\Users\dad\Downloads\x.pdf"), mem(r"C:\Users\dad\Downloads\x (1).pdf")], ..g.clone() };
        assert_eq!(plan(&both, Some(dl), Keep::Smart), vec![false, true]);
        // Nothing of this group in Downloads.
        assert_eq!(plan(&spread, Some(dl), Keep::Smart), vec![false, false]);
        // A protected copy in scope is never picked.
        let mut prot = g.clone();
        prot.members[0].protected = Some("part of a code or game project");
        assert_eq!(plan(&prot, Some(dl), Keep::Smart), vec![false; 4]);

        let spots = breakdown(std::slice::from_ref(&g), Some(Path::new(r"C:\Users\dad")), Keep::Smart);
        assert_eq!(spots.len(), 2, "{spots:#?}");
        let pics = spots.iter().find(|s| s.path.ends_with("Pictures")).unwrap();
        let dls = spots.iter().find(|s| s.path.ends_with("Downloads")).unwrap();
        // Pictures holds the kept copy plus two extras; Downloads holds one extra.
        assert_eq!((pics.copies, pics.removable), (2, 2));
        assert_eq!((dls.copies, dls.removable), (1, 1));
        let drives = breakdown(std::slice::from_ref(&g), None, Keep::Smart);
        assert_eq!(drives.len(), 1);
        assert_eq!(drives[0].copies, 3);
        assert_eq!(drives[0].path, PathBuf::from(r"C:\"));
        let _ = fs::remove_dir_all(&d);
    }
}
