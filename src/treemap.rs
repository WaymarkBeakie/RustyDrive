//! Nested squarified treemap layout (Bruls, Huizing & van Wijk), independent of any UI toolkit.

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
    /// Many items too small to draw, merged into one block. `node` is their folder.
    Rest,
}

#[derive(Clone, Copy, Debug)]
pub struct Tile {
    pub node: u32,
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
}

impl Default for Options {
    fn default() -> Self {
        Options { header: 15.0, header_min: (60.0, 36.0), min_area: 6.0, padding: 2.0 }
    }
}

/// Lays out `root` into `bounds`. Parents precede children in the output.
pub fn layout(tree: &Tree, root: u32, bounds: Rect, metric: Metric, opt: &Options) -> Vec<Tile> {
    let mut out = Vec::new();
    if tree.value(root, metric) == 0 || bounds.w < 1.0 || bounds.h < 1.0 {
        return out;
    }
    lay_node(tree, root, bounds, metric, opt, 0, &mut out);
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
    let n = tree.node(node);
    if !n.is_dir {
        out.push(Tile { node, rect, kind: TileKind::File, depth });
        return;
    }
    let header = rect.w >= opt.header_min.0 && rect.h >= opt.header_min.1;
    out.push(Tile { node, rect, kind: TileKind::Dir { header }, depth });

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
    if rest * scale >= 1.0 {
        items.push((u32::MAX, rest));
    }

    let mut rects = Vec::with_capacity(items.len());
    squarify(&items.iter().map(|i| i.1).collect::<Vec<_>>(), inner, &mut rects);
    for ((child, _), r) in items.into_iter().zip(rects) {
        if child == u32::MAX {
            out.push(Tile { node, rect: r, kind: TileKind::Rest, depth: depth + 1 });
        } else {
            lay_node(tree, child, r, metric, opt, depth + 1, out);
        }
    }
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
}
