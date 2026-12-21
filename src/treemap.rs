//! Nested squarified treemap layout (Bruls, Huizing & van Wijk), independent of any UI toolkit.

use crate::kind::Kind;
use crate::tree::{Metric, Tree};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn area(&self) -> f32 {
        self.w * self.h
    }
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileKind {
    /// A folder background; `header` says a title strip was reserved at its top.
    Dir { header: bool },
    File,
    /// A folder drawn as one block (past the detail level, or too small to open),
    /// coloured by the kind of file that takes most of its space.
    Folder { kind: Kind },
    /// Many items too small to draw, merged into one block. `node` is their folder.
    Rest,
}

#[derive(Clone, Copy, Debug)]
pub struct Tile {
    pub node: u32,
    /// For a collapsed chain of single-child folders, the outermost one (else `node`).
    pub chain_top: u32,
    pub rect: Rect,
    pub kind: TileKind,
    pub depth: u16,
}

pub struct Options {
    /// Height reserved for a folder's title strip.
    pub header: f32,
    /// Folders need at least this width and height to get a title strip.
    pub header_min: (f32, f32),
    /// Items smaller than this many square pixels are merged into a `Rest` tile.
    pub min_area: f32,
    /// Gap between a folder's edge and its contents.
    pub padding: f32,
    /// Folder levels opened below the root; deeper folders are drawn as blocks. 0 = all.
    pub max_depth: u16,
}

impl Default for Options {
    fn default() -> Self {
        Options { header: 18.0, header_min: (110.0, 64.0), min_area: 40.0, padding: 3.0, max_depth: 3 }
    }
}

/// Lays out `root` into `bounds`. Parents precede children in the output.
pub fn layout(tree: &Tree, root: u32, bounds: Rect, metric: Metric, opt: &Options) -> Vec<Tile> {
    let mut out = Vec::new();
    if tree.value(root, metric) == 0 || bounds.w < 1.0 || bounds.h < 1.0 {
        return out;
    }
    lay_node(tree, root, snap(bounds), metric, opt, 0, &mut out);
    out
}

fn lay_node(
    tree: &Tree,
    node: u32,
    rect: Rect,
    metric: Metric,
    opt: &Options,
    depth: u16,
    out: &mut Vec<Tile>,
) {
    let top_node = node;
    let n = tree.node(node);
    if !n.is_dir {
        out.push(Tile { node, chain_top: node, rect, kind: TileKind::File, depth });
        return;
    }
    // Folders that only hold one big subfolder (Steam > steamapps > common) share one header.
    let mut node = node;
    if depth > 0 {
        while let Some(&c) = tree.children(node).first() {
            let total = tree.value(node, metric);
            if !tree.node(c).is_dir || total == 0 || tree.value(c, metric) as f64 / (total as f64) < 0.97 {
                break;
            }
            node = c;
        }
    }
    let room = rect.w >= opt.header_min.0 && rect.h >= opt.header_min.1;
    let past_detail = opt.max_depth > 0 && depth >= opt.max_depth;
    if depth > 0 && (past_detail || !room) {
        let kind = dominant_kind(tree, node, metric);
        out.push(Tile { node, chain_top: top_node, rect, kind: TileKind::Folder { kind }, depth });
        return;
    }
    let header = room;
    out.push(Tile { node, chain_top: top_node, rect, kind: TileKind::Dir { header }, depth });

    let pad = opt.padding;
    let top = if header { opt.header } else { pad };
    let inner = Rect {
        x: rect.x + pad,
        y: rect.y + top,
        w: rect.w - pad * 2.0,
        h: rect.h - top - pad,
    };
    if inner.w < 2.0 || inner.h < 2.0 {
        return;
    }
    let total = tree.value(node, metric) as f64;
    if total <= 0.0 {
        return;
    }
    let scale = inner.area() as f64 / total;

    let mut items: Vec<(u32, f64)> = Vec::new();
    let mut shown = 0f64;
    for &c in tree.children(node) {
        let v = tree.value(c, metric) as f64;
        if v * scale < opt.min_area as f64 {
            break; // children are sorted largest first
        }
        items.push((c, v));
        shown += v;
    }
    let rest = total - shown;
    // Mostly too-small items (thousands of similar files): one block reads better.
    if depth > 0 && rest > total * 0.5 {
        out.pop();
        let kind = dominant_kind(tree, node, metric);
        out.push(Tile { node, chain_top: top_node, rect, kind: TileKind::Folder { kind }, depth });
        return;
    }
    if rest * scale >= 1.0 {
        items.push((u32::MAX, rest));
    }

    let mut rects = Vec::with_capacity(items.len());
    squarify(&items.iter().map(|i| i.1).collect::<Vec<_>>(), inner, &mut rects);
    for ((child, _), r) in items.into_iter().zip(rects) {
        let r = snap(r);
        if r.w < 1.0 || r.h < 1.0 {
            continue;
        }
        if child == u32::MAX {
            out.push(Tile { node, chain_top: node, rect: r, kind: TileKind::Rest, depth: depth + 1 });
        } else {
            lay_node(tree, child, r, metric, opt, depth + 1, out);
        }
    }
}

/// Rounds the edges to whole pixels; neighbours share edges, so they stay flush.
fn snap(r: Rect) -> Rect {
    let (x0, y0) = (r.x.round(), r.y.round());
    let (x1, y1) = ((r.x + r.w).round(), (r.y + r.h).round());
    Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
}

/// The file kind that takes the most space below `node`.
pub fn dominant_kind(tree: &Tree, node: u32, metric: Metric) -> Kind {
    let mut totals = [0u64; Kind::ALL.len()];
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        let nd = tree.node(n);
        if nd.is_dir {
            stack.extend_from_slice(tree.children(n));
        } else {
            totals[nd.kind as usize] += tree.value(n, metric);
        }
    }
    let best = (1..totals.len()).max_by_key(|&i| totals[i]).unwrap_or(0);
    if totals[best] == 0 { Kind::Folder } else { Kind::ALL[best] }
}

/// Splits `rect` into one rectangle per value (largest first), keeping them close to square.
pub fn squarify(values: &[f64], rect: Rect, out: &mut Vec<Rect>) {
    let total: f64 = values.iter().sum();
    if total <= 0.0 || values.is_empty() {
        return;
    }
    let (mut x, mut y, mut w, mut h) = (rect.x as f64, rect.y as f64, rect.w as f64, rect.h as f64);
    let scale = w * h / total;
    let mut i = 0;
    while i < values.len() {
        let short = w.min(h);
        // Grow the row while it makes the worst aspect ratio better.
        let mut j = i;
        let (mut sum, mut min, mut max) = (0f64, f64::MAX, 0f64);
        let mut best = f64::MAX;
        while j < values.len() {
            let v = values[j] * scale;
            let (s, mn, mx) = (sum + v, min.min(v), max.max(v));
            let worst = ((short * short * mx) / (s * s)).max((s * s) / (short * short * mn));
            if j > i && worst > best {
                break;
            }
            best = worst;
            sum = s;
            min = mn;
            max = mx;
            j += 1;
        }
        let last_row = j == values.len();
        if w >= h {
            // Column along the left edge.
            let cw = if last_row { w } else { sum / h };
            let mut cy = y;
            for (k, &v) in values[i..j].iter().enumerate() {
                let ch = if k + 1 == j - i { y + h - cy } else { v * scale / cw };
                out.push(Rect { x: x as f32, y: cy as f32, w: cw as f32, h: ch as f32 });
                cy += ch;
            }
            x += cw;
            w -= cw;
        } else {
            // Row along the top edge.
            let rh = if last_row { h } else { sum / w };
            let mut cx = x;
            for (k, &v) in values[i..j].iter().enumerate() {
                let rw = if k + 1 == j - i { x + w - cx } else { v * scale / rh };
                out.push(Rect { x: cx as f32, y: y as f32, w: rw as f32, h: rh as f32 });
                cx += rw;
            }
            y += rh;
            h -= rh;
        }
        i = j;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squarify_fills_area_proportionally() {
        let values = [6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0];
        let r = Rect { x: 0.0, y: 0.0, w: 600.0, h: 400.0 };
        let mut out = Vec::new();
        squarify(&values, r, &mut out);
        assert_eq!(out.len(), values.len());
        let total: f64 = values.iter().sum();
        let mut area = 0.0;
        for (v, rect) in values.iter().zip(&out) {
            let expect = v / total * 240_000.0;
            assert!((rect.area() as f64 - expect).abs() < 1.0, "{rect:?} vs {expect}");
            assert!(rect.x >= -0.01 && rect.y >= -0.01);
            assert!(rect.x + rect.w <= 600.01 && rect.y + rect.h <= 400.01);
            area += rect.area() as f64;
        }
        assert!((area - 240_000.0).abs() < 1.0);
    }

    #[test]
    fn limits_depth_snaps_edges_and_collapses_chains() {
        use crate::tree::{FlatEntry, ROOT, ScanSource};
        let e = |parent: u32, name: &str, is_dir: bool, size: u64| FlatEntry { parent, name: name.into(), is_dir, size, alloc: size, modified: 0 };
        // root > Steam > steamapps > common > {GameA > files, GameB > files}
        let entries = vec![
            e(0, "", true, 0),
            e(0, "Steam", true, 0),
            e(1, "steamapps", true, 0),
            e(2, "common", true, 0),
            e(3, "GameA", true, 0),
            e(3, "GameB", true, 0),
            e(4, "a1.pak", false, 6000),
            e(4, "a2.pak", false, 4000),
            e(5, "b1.pak", false, 5000),
            e(0, "notes.txt", false, 3000),
        ];
        let mut tree = Tree::build(entries, "C:\\".into(), ScanSource::Walk, false);
        tree.sort_children(Metric::Logical);
        let opt = Options { max_depth: 2, ..Options::default() };
        let tiles = layout(&tree, ROOT, Rect { x: 0.3, y: 0.7, w: 801.0, h: 599.5 }, Metric::Logical, &opt);
        for t in &tiles {
            assert_eq!(t.rect.x.fract(), 0.0);
            assert_eq!(t.rect.w.fract(), 0.0);
        }
        // Steam > steamapps > common is one tile; games are blocks; no individual .pak files.
        let names: Vec<&str> = tiles.iter().map(|t| tree.name(t.node)).collect();
        assert!(names.contains(&"common") && !names.contains(&"steamapps"), "{names:?}");
        let common = tiles.iter().find(|t| tree.name(t.node) == "common").unwrap();
        assert_eq!(tree.name(common.chain_top), "Steam");
        assert!(tiles.iter().any(|t| tree.name(t.node) == "GameA" && matches!(t.kind, TileKind::Folder { .. })));
        assert!(!names.contains(&"a1.pak"), "{names:?}");
    }
}
