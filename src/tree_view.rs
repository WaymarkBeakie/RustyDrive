//! The folder tree list on the left: expandable rows sorted by size, virtualised for speed.

use disk_sweep::format_size;
use disk_sweep::tree::{Metric, ROOT, Tree};
use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Shape, Stroke, Ui, pos2, vec2};
use std::collections::HashSet;

/// At most this many children are listed under one folder; the rest are summarised.
const MAX_CHILDREN: usize = 500;
const ROW_H: f32 = 20.0;
const INDENT: f32 = 14.0;

enum Row {
    Node { node: u32, depth: u16 },
    More { parent: u32, hidden: usize, depth: u16 },
}

#[derive(Default)]
pub struct TreeView {
    expanded: HashSet<u32>,
    rows: Vec<Row>,
    dirty: bool,
    scroll_to: Option<u32>,
}

#[derive(Default)]
pub struct Output {
    pub selected: Option<u32>,
    pub zoom: Option<u32>,
}

impl TreeView {
    pub fn reset(&mut self) {
        self.expanded.clear();
        self.expanded.insert(ROOT);
        self.rows.clear();
        self.dirty = true;
        self.scroll_to = None;
    }

    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    /// Expands every folder above `node` and scrolls it into view.
    pub fn reveal(&mut self, tree: &Tree, node: u32) {
        let chain = tree.ancestry(node);
        for &a in &chain[..chain.len() - 1] {
            self.expanded.insert(a);
        }
        self.dirty = true;
        self.scroll_to = Some(node);
    }

    fn rebuild(&mut self, tree: &Tree) {
        self.rows.clear();
        let mut stack = vec![(ROOT, 0u16)];
        while let Some((node, depth)) = stack.pop() {
            self.rows.push(Row::Node { node, depth });
            if !self.expanded.contains(&node) {
                continue;
            }
            let kids = tree.children(node);
            let shown = kids.len().min(MAX_CHILDREN);
            // Pushed in reverse so they pop (and list) largest first; the summary row comes last.
            if kids.len() > shown {
                stack.push((u32::MAX - node, depth + 1));
            }
            for &c in kids[..shown].iter().rev() {
                stack.push((c, depth + 1));
            }
        }
        // Replace the placeholder entries for "more" rows.
        for row in &mut self.rows {
            if let Row::Node { node, depth } = *row
                && node as usize >= tree.len() {
                    let parent = u32::MAX - node;
                    *row = Row::More { parent, hidden: tree.children(parent).len() - MAX_CHILDREN, depth };
                }
        }
        self.dirty = false;
    }

    pub fn show(&mut self, ui: &mut Ui, tree: &Tree, metric: Metric, selected: Option<u32>) -> Output {
        if self.dirty {
            self.rebuild(tree);
        }
        let mut out = Output::default();
        let mut toggle = None;
        ui.spacing_mut().item_spacing.y = 0.0;

        let mut area = egui::ScrollArea::both().auto_shrink([false, false]).id_salt("folder_tree");
        if let Some(target) = self.scroll_to.take()
            && let Some(i) = self.rows.iter().position(|r| matches!(r, Row::Node { node, .. } if *node == target)) {
                area = area.vertical_scroll_offset((i as f32 * ROW_H - 120.0).max(0.0));
            }
        let rows = &self.rows;
        let expanded = &self.expanded;
        area.show_rows(ui, ROW_H, rows.len(), |ui, range| {
            let width = ui.available_width().max(360.0);
            for row in &rows[range] {
                let (rect, resp) = ui.allocate_exact_size(vec2(width, ROW_H), Sense::click());
                let painter = ui.painter();
                match *row {
                    Row::More { parent, hidden, depth } => {
                        let x = rect.left() + 8.0 + depth as f32 * INDENT + 14.0;
                        painter.text(
                            pos2(x, rect.center().y),
                            Align2::LEFT_CENTER,
                            format!("… {} more smaller items", disk_sweep::format_count(hidden as u64)),
                            FontId::proportional(12.5),
                            Color32::from_gray(130),
                        );
                        if resp.clicked() {
                            out.selected = Some(parent);
                        }
                    }
                    Row::Node { node, depth } => {
                        let n = tree.node(node);
                        let is_sel = selected == Some(node);
                        if is_sel {
                            painter.rect_filled(rect, 2.0, Color32::from_rgb(52, 76, 120));
                        } else if resp.hovered() {
                            painter.rect_filled(rect, 2.0, Color32::from_white_alpha(10));
                        }
                        let x0 = rect.left() + 6.0 + depth as f32 * INDENT;
                        let arrow = Rect::from_min_size(pos2(x0, rect.top()), vec2(14.0, ROW_H));
                        let open = expanded.contains(&node);
                        if n.child_count > 0 {
                            draw_arrow(painter, arrow.center(), open);
                        }
                        let swatch = Rect::from_center_size(pos2(x0 + 22.0, rect.center().y), vec2(9.0, 9.0));
                        let c = n.kind.rgb();
                        painter.rect_filled(swatch, 2.0, Color32::from_rgb(c[0], c[1], c[2]));

                        let value = tree.value(node, metric);
                        let size_x = rect.right() - 6.0;
                        let bar = Rect::from_min_size(pos2(rect.right() - 150.0, rect.center().y - 4.0), vec2(56.0, 8.0));
                        let name_clip = Rect::from_min_max(pos2(x0 + 30.0, rect.top()), pos2(bar.left() - 6.0, rect.bottom()));
                        let name_color = if is_sel { Color32::WHITE } else { Color32::from_gray(215) };
                        painter.with_clip_rect(name_clip).text(
                            pos2(name_clip.left(), rect.center().y),
                            Align2::LEFT_CENTER,
                            tree.name(node),
                            FontId::proportional(13.0),
                            name_color,
                        );
                        let frac = if node == ROOT {
                            1.0
                        } else {
                            let p = tree.value(n.parent, metric);
                            if p == 0 { 0.0 } else { value as f32 / p as f32 }
                        };
                        painter.rect_filled(bar, 2.0, Color32::from_gray(45));
                        painter.rect_filled(
                            Rect::from_min_size(bar.min, vec2(bar.width() * frac.clamp(0.0, 1.0), bar.height())),
                            2.0,
                            Color32::from_rgb(90, 150, 230),
                        );
                        painter.text(
                            pos2(size_x, rect.center().y),
                            Align2::RIGHT_CENTER,
                            format_size(value),
                            FontId::monospace(12.0),
                            Color32::from_gray(200),
                        );

                        let on_arrow = resp.interact_pointer_pos().is_some_and(|p| p.x < arrow.right() + 2.0);
                        if resp.clicked() {
                            if on_arrow && n.child_count > 0 {
                                toggle = Some(node);
                            } else {
                                out.selected = Some(node);
                            }
                        }
                        if resp.double_clicked() && n.is_dir && !on_arrow {
                            toggle = Some(node);
                            out.zoom = Some(node);
                        }
                    }
                }
            }
        });

        if let Some(node) = toggle {
            if !self.expanded.remove(&node) {
                self.expanded.insert(node);
            }
            self.dirty = true;
        }
        out
    }
}

fn draw_arrow(painter: &egui::Painter, c: egui::Pos2, open: bool) {
    let color = Color32::from_gray(170);
    let pts = if open {
        vec![pos2(c.x - 4.0, c.y - 2.0), pos2(c.x + 4.0, c.y - 2.0), pos2(c.x, c.y + 3.0)]
    } else {
        vec![pos2(c.x - 2.0, c.y - 4.0), pos2(c.x + 3.0, c.y), pos2(c.x - 2.0, c.y + 4.0)]
    };
    painter.add(Shape::convex_polygon(pts, color, Stroke::NONE));
}
