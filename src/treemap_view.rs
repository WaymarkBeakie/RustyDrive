//! Draws the treemap, handles hover / click / double-click / right-click on it.

use disk_sweep::format_size;
use disk_sweep::kind::Kind;
use disk_sweep::tree::{Metric, Tree};
use disk_sweep::treemap::{self, Options, Tile, TileKind};
use eframe::egui::{
    self, Align2, Color32, FontId, Mesh, Rect, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2,
};
use std::collections::HashMap;

#[derive(PartialEq, Clone, Copy)]
struct Key {
    generation: u64,
    root: u32,
    metric: Metric,
    rect: [i32; 4],
}

pub struct Cache {
    key: Key,
    tiles: Vec<Tile>,
    shape: Shape,
    /// node -> tile index, for highlighting the selection.
    by_node: HashMap<u32, usize>,
}

#[derive(Clone, Copy)]
pub enum MenuAction {
    Zoom(u32),
    Explorer(u32),
    CopyPath(u32),
    Remove(u32),
}

#[derive(Default)]
pub struct Output {
    pub clicked: Option<u32>,
    pub double_clicked: Option<u32>,
    pub menu: Option<MenuAction>,
}

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    tree: &Tree,
    generation: u64,
    root: u32,
    metric: Metric,
    selected: Option<u32>,
    cache: &mut Option<Cache>,
    menu_node: &mut Option<u32>,
) -> Output {
    let mut out = Output::default();
    let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click());
    let key = Key {
        generation,
        root,
        metric,
        rect: [rect.min.x as i32, rect.min.y as i32, rect.width() as i32, rect.height() as i32],
    };
    if cache.as_ref().is_none_or(|c| c.key != key) {
        *cache = Some(build(tree, key, rect, metric));
    }
    let cache = cache.as_ref().unwrap();
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, Color32::from_gray(18));
    painter.add(cache.shape.clone());
    draw_labels(&painter, tree, &cache.tiles, metric);

    // Selection: the selected item's tile, or its nearest visible ancestor.
    if let Some(sel) = selected {
        let tile = tree.ancestry(sel).iter().rev().find_map(|n| cache.by_node.get(n).copied());
        if let Some(i) = tile {
            let r = to_rect(cache.tiles[i].rect);
            painter.rect_stroke(r.shrink(1.0), 0.0, Stroke::new(2.5, Color32::from_rgb(255, 220, 60)), StrokeKind::Inside);
        }
    }

    let hit = resp
        .hover_pos()
        .and_then(|p| cache.tiles.iter().rposition(|t| t.rect.contains(p.x, p.y)));
    if let Some(i) = hit {
        let t = cache.tiles[i];
        let r = to_rect(t.rect);
        painter.rect_stroke(r, 0.0, Stroke::new(1.5, Color32::WHITE), StrokeKind::Inside);
        let node = t.node;
        let resp = resp.clone().on_hover_ui_at_pointer(|ui| tooltip(ui, tree, t, metric));
        if resp.clicked() {
            out.clicked = Some(node);
        }
        if resp.double_clicked() {
            out.double_clicked = Some(node);
        }
        if resp.secondary_clicked() {
            *menu_node = Some(node);
        }
    }

    resp.context_menu(|ui| {
        let Some(node) = *menu_node else {
            ui.close();
            return;
        };
        ui.label(egui::RichText::new(tree.name(node)).strong());
        ui.separator();
        if tree.node(node).is_dir && ui.button("Zoom into folder").clicked() {
            out.menu = Some(MenuAction::Zoom(node));
            ui.close();
        }
        if ui.button("Show in Explorer").clicked() {
            out.menu = Some(MenuAction::Explorer(node));
            ui.close();
        }
        if ui.button("Copy path").clicked() {
            out.menu = Some(MenuAction::CopyPath(node));
            ui.close();
        }
        ui.separator();
        if ui.button("🗑 Remove…").clicked() {
            out.menu = Some(MenuAction::Remove(node));
            ui.close();
        }
    });
    out
}

fn build(tree: &Tree, key: Key, rect: Rect, metric: Metric) -> Cache {
    let bounds = treemap::Rect { x: rect.min.x, y: rect.min.y, w: rect.width(), h: rect.height() };
    let tiles = treemap::layout(tree, key.root, bounds, metric, &Options::default());
    let mut mesh = Mesh::default();
    mesh.reserve_vertices(tiles.len() * 8);
    mesh.reserve_triangles(tiles.len() * 4);
    let mut by_node = HashMap::with_capacity(tiles.len());
    for (i, t) in tiles.iter().enumerate() {
        let r = to_rect(t.rect);
        match t.kind {
            TileKind::Dir { header } => {
                by_node.insert(t.node, i);
                let g = 30u8.saturating_add((t.depth.min(8) * 5) as u8);
                mesh.add_colored_rect(r, Color32::from_gray(g));
                if header {
                    let h = Rect::from_min_size(r.min, vec2(r.width(), 15.0));
                    mesh.add_colored_rect(h, Color32::from_rgb(g + 22, g + 24, g + 30));
                }
            }
            TileKind::File => {
                by_node.insert(t.node, i);
                let base = tree.node(t.node).kind.rgb();
                if r.width() >= 4.0 && r.height() >= 4.0 {
                    mesh.add_colored_rect(r, shade(base, 0.35));
                    gradient(&mut mesh, r.shrink(0.75), base);
                } else {
                    mesh.add_colored_rect(r, shade(base, 0.9));
                }
            }
            TileKind::Rest => {
                mesh.add_colored_rect(r, Color32::from_gray(62));
            }
        }
    }
    Cache { key, tiles, shape: Shape::mesh(mesh), by_node }
}

/// A light-to-dark diagonal gradient, which gives tiles a soft "cushion" look.
fn gradient(mesh: &mut Mesh, r: Rect, c: [u8; 3]) {
    let i = mesh.vertices.len() as u32;
    mesh.colored_vertex(r.left_top(), shade(c, 1.28));
    mesh.colored_vertex(r.right_top(), shade(c, 1.0));
    mesh.colored_vertex(r.right_bottom(), shade(c, 0.62));
    mesh.colored_vertex(r.left_bottom(), shade(c, 0.95));
    mesh.add_triangle(i, i + 1, i + 2);
    mesh.add_triangle(i, i + 2, i + 3);
}

fn shade(c: [u8; 3], f: f32) -> Color32 {
    let s = |v: u8| (v as f32 * f).clamp(0.0, 255.0) as u8;
    Color32::from_rgb(s(c[0]), s(c[1]), s(c[2]))
}

fn to_rect(r: treemap::Rect) -> Rect {
    Rect::from_min_size(pos2(r.x, r.y), vec2(r.w, r.h))
}

fn draw_labels(painter: &egui::Painter, tree: &Tree, tiles: &[Tile], metric: Metric) {
    let font = FontId::proportional(11.5);
    let mut budget = 1500;
    for t in tiles {
        let r = to_rect(t.rect);
        match t.kind {
            TileKind::Dir { header: true } => {
                let strip = Rect::from_min_size(r.min, vec2(r.width(), 15.0));
                let text = format!("{}   {}", tree.name(t.node), format_size(tree.value(t.node, metric)));
                painter.with_clip_rect(strip.shrink2(vec2(3.0, 0.0))).text(
                    pos2(strip.left() + 4.0, strip.center().y),
                    Align2::LEFT_CENTER,
                    text,
                    font.clone(),
                    Color32::from_gray(225),
                );
            }
            TileKind::File if r.width() >= 46.0 && r.height() >= 15.0 => {
                let base = tree.node(t.node).kind.rgb();
                let lum = 0.299 * base[0] as f32 + 0.587 * base[1] as f32 + 0.114 * base[2] as f32;
                let color = if lum > 150.0 { Color32::from_gray(20) } else { Color32::from_gray(240) };
                let clip = painter.with_clip_rect(r.shrink(2.0));
                let mut p = pos2(r.left() + 4.0, r.top() + 3.0);
                clip.text(p, Align2::LEFT_TOP, tree.name(t.node), font.clone(), color);
                if r.height() >= 30.0 {
                    p.y += 14.0;
                    clip.text(p, Align2::LEFT_TOP, format_size(tree.value(t.node, metric)), font.clone(), color);
                }
            }
            _ => continue,
        }
        budget -= 1;
        if budget == 0 {
            break;
        }
    }
}

fn tooltip(ui: &mut Ui, tree: &Tree, t: Tile, metric: Metric) {
    let node = t.node;
    if t.kind == TileKind::Rest {
        ui.label(format!("Many small items in {}", tree.name(node)));
        ui.weak("Zoom into the folder to see them individually.");
        return;
    }
    let n = tree.node(node);
    ui.label(egui::RichText::new(tree.name(node)).strong());
    ui.weak(tree.path(node).display().to_string());
    ui.label(format!(
        "{}  ·  {}",
        format_size(tree.value(node, metric)),
        if n.is_dir { format!("{} files", disk_sweep::format_count(n.files)) } else { Kind::label(n.kind).to_string() }
    ));
    if n.is_dir {
        ui.weak("Double-click to zoom in");
    }
}

