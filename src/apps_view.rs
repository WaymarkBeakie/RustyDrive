//! The "Apps" tab: installed programs sorted by how much space they use.

use rustydrive::apps::InstalledApp;
use rustydrive::format_size;
use eframe::egui::{self, Align2, Color32, FontId, RichText, Sense, Ui, pos2, vec2};

pub enum Action {
    /// Show the app's folder in the treemap.
    Reveal(usize),
    Uninstall(usize),
}

#[derive(Default)]
pub struct AppsView {
    filter: String,
}

/// `sizes[i]` is (bytes, measured from the scan) for `apps[i]`.
pub fn show(view: &mut AppsView, ui: &mut Ui, apps: &[InstalledApp], sizes: &[(u64, bool)]) -> Option<Action> {
    let mut action = None;
    ui.horizontal(|ui| {
        ui.label("🔍");
        ui.add(egui::TextEdit::singleline(&mut view.filter).hint_text("Filter apps").desired_width(f32::INFINITY));
    });
    ui.add_space(4.0);
    let f = view.filter.to_lowercase();
    let mut order: Vec<usize> = (0..apps.len())
        .filter(|&i| f.is_empty() || apps[i].name.to_lowercase().contains(&f) || apps[i].publisher.to_lowercase().contains(&f))
        .collect();
    order.sort_by_key(|&i| std::cmp::Reverse(sizes.get(i).map(|s| s.0).unwrap_or(0)));

    let row_h = 38.0;
    egui::ScrollArea::vertical().auto_shrink([false, false]).id_salt("apps_list").show_rows(ui, row_h, order.len(), |ui, range| {
        for &i in &order[range] {
            let a = &apps[i];
            let (size, measured) = sizes.get(i).copied().unwrap_or((0, false));
            let width = ui.available_width();
            let (rect, resp) = ui.allocate_exact_size(vec2(width, row_h), Sense::click());
            let p = ui.painter();
            if resp.hovered() {
                p.rect_filled(rect, 3.0, Color32::from_white_alpha(10));
            }
            let btn = egui::Rect::from_min_size(pos2(rect.right() - 78.0, rect.top() + 8.0), vec2(72.0, 22.0));
            let text_clip = egui::Rect::from_min_max(rect.min, pos2(btn.left() - 70.0, rect.bottom()));
            p.with_clip_rect(text_clip).text(pos2(rect.left() + 6.0, rect.top() + 4.0), Align2::LEFT_TOP, &a.name, FontId::proportional(13.5), Color32::from_gray(225));
            let sub = if a.publisher.is_empty() { a.version.clone() } else { a.publisher.clone() };
            p.with_clip_rect(text_clip).text(pos2(rect.left() + 6.0, rect.top() + 21.0), Align2::LEFT_TOP, sub, FontId::proportional(11.0), Color32::from_gray(140));
            let size_text = if size == 0 { "—".to_string() } else if measured { format_size(size) } else { format!("~{}", format_size(size)) };
            p.text(pos2(btn.left() - 8.0, rect.center().y), Align2::RIGHT_CENTER, size_text, FontId::monospace(12.0), Color32::from_gray(200));

            let b = ui.put(btn, egui::Button::new(RichText::new("Uninstall").size(12.0)));
            if b.clicked() {
                action = Some(Action::Uninstall(i));
            } else if resp.clicked() {
                action = Some(Action::Reveal(i));
            }
            let tip = format!(
                "{}\n{}{}",
                a.name,
                a.install_dir.as_ref().map(|d| d.display().to_string()).unwrap_or_else(|| "Install folder unknown".into()),
                if measured { "" } else { "\nSize is the installer's estimate (folder not in this scan)" }
            );
            resp.on_hover_text(tip);
        }
    });
    action
}
