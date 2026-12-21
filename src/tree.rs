//! The scanned size tree: a flat arena of nodes with contiguous child ranges.

use crate::kind::Kind;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::path::PathBuf;
use std::time::Duration;

pub const ROOT: u32 = 0;
pub const NONE: u32 = u32::MAX;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Metric {
    /// Space actually used on disk (allocated clusters; compressed/sparse aware on NTFS).
    Allocated,
    /// Logical file length.
    Logical,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScanSource {
    /// Read straight from the NTFS Master File Table.
    Mft,
    /// Walked directory by directory.
    Walk,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub parent: u32,
    pub first_child: u32,
    pub child_count: u32,
    name_off: u32,
    name_len: u16,
    pub is_dir: bool,
    pub kind: Kind,
    /// Logical size, including everything below a directory.
    pub size: u64,
    /// Allocated size, including everything below a directory.
    pub alloc: u64,
    /// Files below (1 for a file).
    pub files: u64,
    /// Folders below (not counting itself).
    pub dirs: u64,
    /// Last modified, Unix seconds (0 = unknown). For a folder: the newest file below it.
    pub modified: u32,
}

/// One scanned item before the tree is built. Entry 0 is the root; `parent` indexes this list.
pub struct FlatEntry {
    pub parent: u32,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub alloc: u64,
    /// Last modified, Unix seconds (0 = unknown).
    pub modified: u32,
}

#[derive(Clone)]
pub struct Tree {
    pub nodes: Vec<Node>,
    children: Vec<u32>,
    names: String,
    /// Absolute path of the root node, e.g. `C:\` or `D:\Games`.
    pub root_path: PathBuf,
    pub source: ScanSource,
    /// True when allocated sizes are estimates (directory walk), not read from the MFT.
    pub alloc_estimated: bool,
    pub scan_time: Duration,
    /// Folders that could not be read (directory walk only).
    pub unreadable: u64,
    sorted_by: Metric,
}

impl Tree {
    pub fn build(
        mut entries: Vec<FlatEntry>,
        root_path: PathBuf,
        source: ScanSource,
        alloc_estimated: bool,
    ) -> Tree {
        let n = entries.len();
        assert!(n > 0 && n < u32::MAX as usize, "tree needs a root");

        // Repair parents: anything pointing at itself, out of range or at a non-directory
        // hangs off the root instead.
        entries[0].parent = NONE;
        entries[0].is_dir = true;
        for i in 1..n {
            let p = entries[i].parent as usize;
            if p >= n || p == i || !entries[p].is_dir {
                entries[i].parent = ROOT;
            }
        }

        // Children as contiguous ranges (counting sort by parent).
        let mut counts = vec![0u32; n];
        for e in entries.iter().skip(1) {
            counts[e.parent as usize] += 1;
        }
        let mut first = vec![0u32; n];
        let mut acc = 0u32;
        for i in 0..n {
            first[i] = acc;
            acc += counts[i];
        }
        let mut children = vec![0u32; acc as usize];
        let mut fill = first.clone();
        for (i, e) in entries.iter().enumerate().skip(1) {
            let p = e.parent as usize;
            children[fill[p] as usize] = i as u32;
            fill[p] += 1;
        }

        let total_name_bytes: usize = entries.iter().map(|e| e.name.len()).sum();
        let mut names = String::with_capacity(total_name_bytes);
        let mut nodes = Vec::with_capacity(n);
        for (i, e) in entries.iter().enumerate() {
            let name = truncate_name(&e.name);
            let name_off = names.len() as u32;
            names.push_str(name);
            nodes.push(Node {
                parent: e.parent,
                first_child: first[i],
                child_count: counts[i],
                name_off,
                name_len: name.len() as u16,
                is_dir: e.is_dir,
                kind: Kind::classify(name, e.is_dir),
                size: e.size,
                alloc: e.alloc,
                files: if e.is_dir { 0 } else { 1 },
                dirs: 0,
                modified: e.modified,
            });
        }
        drop(entries);

        // Breadth-first order from the root; anything unreachable (a corrupt parent cycle)
        // is simply left out of the totals.
        let mut order: Vec<u32> = Vec::with_capacity(n);
        order.push(ROOT);
        let mut i = 0;
        while i < order.len() {
            let node = &nodes[order[i] as usize];
            let (s, c) = (node.first_child as usize, node.child_count as usize);
            order.extend_from_slice(&children[s..s + c]);
            i += 1;
        }
        for &idx in order.iter().rev() {
            if idx == ROOT {
                continue;
            }
            let (p, size, alloc, files, dirs, is_dir, modified) = {
                let c = &nodes[idx as usize];
                (c.parent, c.size, c.alloc, c.files, c.dirs, c.is_dir, c.modified)
            };
            let parent = &mut nodes[p as usize];
            parent.modified = parent.modified.max(modified);
            parent.size += size;
            parent.alloc += alloc;
            parent.files += files;
            parent.dirs += dirs + is_dir as u64;
        }

        let mut tree = Tree {
            nodes,
            children,
            names,
            root_path,
            source,
            alloc_estimated,
            scan_time: Duration::ZERO,
            unreadable: 0,
            sorted_by: Metric::Logical,
        };
        tree.sort_children(Metric::Allocated);
        tree
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn node(&self, i: u32) -> &Node {
        &self.nodes[i as usize]
    }

    pub fn name(&self, i: u32) -> &str {
        if i == ROOT {
            return self.root_path.to_str().unwrap_or("");
        }
        let n = &self.nodes[i as usize];
        &self.names[n.name_off as usize..n.name_off as usize + n.name_len as usize]
    }

    /// Children, largest first by the metric last passed to [`Tree::sort_children`].
    pub fn children(&self, i: u32) -> &[u32] {
        let n = &self.nodes[i as usize];
        &self.children[n.first_child as usize..(n.first_child + n.child_count) as usize]
    }

    pub fn value(&self, i: u32, m: Metric) -> u64 {
        let n = &self.nodes[i as usize];
        match m {
            Metric::Allocated => n.alloc,
            Metric::Logical => n.size,
        }
    }

    pub fn sort_children(&mut self, m: Metric) {
        if self.sorted_by == m {
            return;
        }
        let nodes = &self.nodes;
        for n in nodes.iter().filter(|n| n.child_count > 1) {
            let s = n.first_child as usize;
            let slice = &mut self.children[s..s + n.child_count as usize];
            slice.sort_unstable_by_key(|&c| {
                let c = &nodes[c as usize];
                Reverse(match m {
                    Metric::Allocated => c.alloc,
                    Metric::Logical => c.size,
                })
            });
        }
        self.sorted_by = m;
    }

    /// Root first, ending with `i`.
    pub fn ancestry(&self, i: u32) -> Vec<u32> {
        let mut chain = vec![i];
        let mut cur = i;
        while cur != ROOT {
            cur = self.nodes[cur as usize].parent;
            if cur == NONE || chain.len() > 4096 {
                break;
            }
            chain.push(cur);
        }
        chain.reverse();
        chain
    }

    pub fn path(&self, i: u32) -> PathBuf {
        let mut p = self.root_path.clone();
        for &a in self.ancestry(i).iter().skip(1) {
            p.push(self.name(a));
        }
        p
    }

    /// Is `node` equal to or below `ancestor`?
    pub fn is_within(&self, node: u32, ancestor: u32) -> bool {
        let mut cur = node;
        loop {
            if cur == ancestor {
                return true;
            }
            if cur == ROOT || cur == NONE {
                return false;
            }
            cur = self.nodes[cur as usize].parent;
        }
    }

    /// Finds the node for an absolute path inside this tree (case-insensitive).
    pub fn find(&self, path: &std::path::Path) -> Option<u32> {
        let root = crate::safety::norm(&self.root_path);
        let target = crate::safety::norm(path);
        if target == root {
            return Some(ROOT);
        }
        if !crate::safety::is_inside(&target, &root) {
            return None;
        }
        let rest = &path.to_string_lossy()[root.trim_end_matches('\\').len()..];
        let mut cur = ROOT;
        for part in rest.split(['\\', '/']).filter(|p| !p.is_empty()) {
            cur = *self.children(cur).iter().find(|&&c| {
                let n = self.name(c);
                n.eq_ignore_ascii_case(part) || n.to_lowercase() == part.to_lowercase()
            })?;
        }
        Some(cur)
    }

    /// Takes a node (and everything below it) out of the tree, updating totals above it.
    pub fn remove(&mut self, node: u32) {
        if node == ROOT {
            return;
        }
        let parent = self.nodes[node as usize].parent;
        if parent == NONE {
            return;
        }
        let (s, c) = {
            let p = &self.nodes[parent as usize];
            (p.first_child as usize, p.child_count as usize)
        };
        if let Some(pos) = self.children[s..s + c].iter().position(|&x| x == node) {
            self.children.copy_within(s + pos + 1..s + c, s + pos);
            self.nodes[parent as usize].child_count -= 1;
        }
        let n = self.nodes[node as usize].clone();
        let mut cur = parent;
        while cur != NONE {
            let a = &mut self.nodes[cur as usize];
            a.size = a.size.saturating_sub(n.size);
            a.alloc = a.alloc.saturating_sub(n.alloc);
            a.files = a.files.saturating_sub(n.files);
            a.dirs = a.dirs.saturating_sub(n.dirs + n.is_dir as u64);
            cur = a.parent;
        }
        self.nodes[node as usize].parent = NONE;
        self.resort_ancestry(parent);
    }

    /// Replaces everything below `node` with a freshly scanned subtree.
    pub fn graft(&mut self, node: u32, sub: Tree) {
        let old = self.nodes[node as usize].clone();
        let offset = self.nodes.len() as u32;
        let child_base = self.children.len() as u32;
        let map = |i: u32| if i == ROOT { node } else { offset + i - 1 };
        for i in 1..sub.nodes.len() as u32 {
            let sn = &sub.nodes[i as usize];
            let name = sub.name(i);
            let name_off = self.names.len() as u32;
            self.names.push_str(name);
            self.nodes.push(Node {
                parent: map(sn.parent),
                first_child: child_base + sn.first_child,
                child_count: sn.child_count,
                name_off,
                name_len: name.len() as u16,
                ..sn.clone()
            });
        }
        self.children.extend(sub.children.iter().map(|&c| map(c)));
        let sr = &sub.nodes[ROOT as usize];
        {
            let n = &mut self.nodes[node as usize];
            n.first_child = child_base + sr.first_child;
            n.child_count = sr.child_count;
            n.size = sr.size;
            n.alloc = sr.alloc;
            n.files = sr.files;
            n.dirs = sr.dirs;
        }
        let mut cur = old.parent;
        while cur != NONE {
            let a = &mut self.nodes[cur as usize];
            a.size = a.size.saturating_sub(old.size) + sr.size;
            a.alloc = a.alloc.saturating_sub(old.alloc) + sr.alloc;
            a.files = a.files.saturating_sub(old.files) + sr.files;
            a.dirs = a.dirs.saturating_sub(old.dirs) + sr.dirs;
            cur = a.parent;
        }
        let m = self.sorted_by;
        self.sorted_by = if m == Metric::Allocated { Metric::Logical } else { Metric::Allocated };
        self.sort_children(m);
    }

    /// Re-sorts the child lists from `node` up to the root after a size change.
    fn resort_ancestry(&mut self, node: u32) {
        let m = self.sorted_by;
        let mut cur = node;
        while cur != NONE {
            let n = &self.nodes[cur as usize];
            let (s, c) = (n.first_child as usize, n.child_count as usize);
            let nodes = &self.nodes;
            self.children[s..s + c].sort_unstable_by_key(|&x| {
                let x = &nodes[x as usize];
                Reverse(match m {
                    Metric::Allocated => x.alloc,
                    Metric::Logical => x.size,
                })
            });
            cur = self.nodes[cur as usize].parent;
        }
    }

    /// The `n` largest files anywhere below `under`, largest first.
    pub fn largest_files(&self, under: u32, n: usize, m: Metric) -> Vec<u32> {
        let mut heap: BinaryHeap<Reverse<(u64, u32)>> = BinaryHeap::with_capacity(n + 1);
        let mut stack = vec![under];
        while let Some(i) = stack.pop() {
            let node = &self.nodes[i as usize];
            if node.is_dir {
                for &c in self.children(i) {
                    let v = self.value(c, m);
                    // Children are sorted by size, so nothing after this can qualify.
                    if heap.len() == n && v <= heap.peek().map(|r| r.0.0).unwrap_or(0) {
                        break;
                    }
                    stack.push(c);
                }
            } else {
                let v = self.value(i, m);
                heap.push(Reverse((v, i)));
                if heap.len() > n {
                    heap.pop();
                }
            }
        }
        let mut v: Vec<(u64, u32)> = heap.into_iter().map(|r| r.0).collect();
        v.sort_unstable_by(|a, b| b.cmp(a));
        v.into_iter().map(|(_, i)| i).collect()
    }
}

fn truncate_name(s: &str) -> &str {
    if s.len() <= u16::MAX as usize {
        return s;
    }
    let mut end = u16::MAX as usize;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(parent: u32, name: &str, is_dir: bool, size: u64) -> FlatEntry {
        FlatEntry { parent, name: name.into(), is_dir, size, alloc: size, modified: 0 }
    }

    #[test]
    fn builds_and_aggregates() {
        let t = Tree::build(
            vec![
                e(NONE, "", true, 0),
                e(0, "a", true, 0),
                e(1, "big.bin", false, 100),
                e(1, "small.txt", false, 5),
                e(0, "c.iso", false, 50),
                e(99, "orphan", false, 7), // bad parent -> root
                e(4, "under_file", false, 1), // parent is a file -> root
            ],
            PathBuf::from("X:\\"),
            ScanSource::Walk,
            false,
        );
        assert_eq!(t.node(ROOT).size, 163);
        assert_eq!(t.node(ROOT).files, 5);
        assert_eq!(t.node(ROOT).dirs, 1);
        assert_eq!(t.node(1).size, 105);
        let kids: Vec<&str> = t.children(ROOT).iter().map(|&c| t.name(c)).collect();
        assert_eq!(kids, vec!["a", "c.iso", "orphan", "under_file"]);
        assert_eq!(t.path(2), PathBuf::from("X:\\a\\big.bin"));
        let top = t.largest_files(ROOT, 2, Metric::Logical);
        assert_eq!(top.iter().map(|&i| t.name(i)).collect::<Vec<_>>(), vec!["big.bin", "c.iso"]);
        assert!(t.is_within(2, 1));
        assert!(!t.is_within(4, 1));
    }

    #[test]
    fn find_remove_graft() {
        let mut t = Tree::build(
            vec![
                e(NONE, "", true, 0),
                e(0, "Apps", true, 0),
                e(1, "Big", true, 0),
                e(2, "a.bin", false, 100),
                e(2, "b.bin", false, 50),
                e(1, "small.txt", false, 5),
            ],
            PathBuf::from("X:\\"),
            ScanSource::Walk,
            false,
        );
        let big = t.find(std::path::Path::new(r"x:\apps\BIG")).unwrap();
        assert_eq!(t.name(big), "Big");
        assert_eq!(t.find(std::path::Path::new(r"X:\Apps\nope")), None);

        // Only b.bin is left after a partial delete.
        let sub = Tree::build(
            vec![e(NONE, "", true, 0), e(0, "b.bin", false, 50)],
            PathBuf::from(r"X:\Apps\Big"),
            ScanSource::Walk,
            false,
        );
        t.graft(big, sub);
        assert_eq!(t.node(ROOT).size, 55);
        assert_eq!(t.node(ROOT).files, 2);
        assert_eq!(t.children(big).len(), 1);
        assert!(t.find(std::path::Path::new(r"X:\Apps\Big\b.bin")).is_some());
        assert!(t.find(std::path::Path::new(r"X:\Apps\Big\a.bin")).is_none());

        t.remove(big);
        assert_eq!(t.node(ROOT).size, 5);
        assert_eq!(t.node(ROOT).files, 1);
        assert_eq!(t.node(ROOT).dirs, 1);
        assert!(t.find(std::path::Path::new(r"X:\Apps\Big")).is_none());
        assert_eq!(t.children(1).len(), 1);
    }
}
