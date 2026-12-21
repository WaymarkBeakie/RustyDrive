//! Main window: toolbar, breadcrumbs, folder tree, treemap, details panel and status bar.

use crate::apps_view::{self, AppsView};
use crate::cleanup_view::{self, DupesView, SuggestView};
use crate::removal_ui::{DeleteRequest, Removal};
use crate::tree_view::TreeView;
use crate::treemap_view::{self, MenuAction};
use rustydrive::apps::{self, InstalledApp};
use rustydrive::drives::{self, DriveInfo};
use rustydrive::leftovers::Target as LeftoverTarget;
use rustydrive::safety::Rules;
use rustydrive::{remove, walk};
use rustydrive::kind::Kind;
use rustydrive::scan::{self, Progress, ScanResult};
use rustydrive::tree::{Metric, ROOT, ScanSource, Tree};
use rustydrive::{format_count, format_size};
use eframe::egui::{self, Color32, RichText, Ui};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const LARGEST_FILES: usize = 40;

/// (tree generation, apps-list version).
type AppSizesKey = (u64, u64);

enum Target {
    Volume(String),
    Folder(PathBuf),
}

struct Running {
    progress: Arc<Progress>,
    handle: Option<JoinHandle<Result<ScanResult, String>>>,
    started: Instant,
    label: String,
}

enum Action {
    /// Select a node; `reveal` also expands and scrolls the folder tree to it.
    Select(u32, bool),
    Zoom(u32),
    Explorer(u32),
    CopyPath(u32),
    /// Open the remove dialog for a node.
    Remove(u32),
    Uninstall(usize),
    /// Select and zoom to an installed app's folder.
    RevealApp(usize),
}

#[derive(PartialEq, Clone, Copy)]
enum MainView {
    Treemap,
    Suggestions,
    Duplicates,
}

#[derive(PartialEq, Clone, Copy)]
enum LeftTab {
    Folders,
    Apps,
}

pub struct App {
    logo: egui::TextureHandle,
    drives: Vec<DriveInfo>,
    drive: usize,
    running: Option<Running>,
    /// Everything that was scanned.
    full_tree: Option<Tree>,
    /// What is displayed: `full_tree` minus system items unless `show_system`.
    tree: Option<Tree>,
    show_system: bool,
    hidden_bytes: u64,
    /// Folder levels the treemap opens (0 = every file).
    detail: u16,
    /// Bumped for every new tree, so caches keyed on it are dropped.
    generation: u64,
    metric: Metric,
    view_root: u32,
    selected: Option<u32>,
    tree_view: TreeView,
    treemap_cache: Option<treemap_view::Cache>,
    menu_node: Option<u32>,
    largest: Option<(u64, u32, Metric, Vec<u32>)>,
    notice: Option<String>,
    error: Option<String>,
    apps: Vec<InstalledApp>,
    apps_version: u64,
    /// (generation, apps_version) -> per-app (size, measured).
    app_sizes: Option<(AppSizesKey, Vec<(u64, bool)>)>,
    apps_view: AppsView,
    left_tab: LeftTab,
    removal: Removal,
    rules: Rules,
    recycle_bin: Option<(u64, u64)>,
    main_view: MainView,
    suggest_view: SuggestView,
    dupes_view: DupesView,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        crate::fonts::install(&cc.egui_ctx);
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        crate::titlebar::make_dark(cc);
        let drives = drives::list();
        let drive = drives.iter().position(|d| d.root.starts_with('C')).unwrap_or(0);
        let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).expect("bundled icon is a valid png");
        let image = egui::ColorImage::from_rgba_unmultiplied([icon.width as usize, icon.height as usize], &icon.rgba);
        let logo = cc.egui_ctx.load_texture("logo", image, egui::TextureOptions::LINEAR);
        let mut app = App {
            logo,
            drives,
            drive,
            running: None,
            full_tree: None,
            tree: None,
            show_system: false,
            hidden_bytes: 0,
            detail: 3,
            generation: 0,
            metric: Metric::Allocated,
            view_root: ROOT,
            selected: None,
            tree_view: TreeView::default(),
            treemap_cache: None,
            menu_node: None,
            largest: None,
            notice: None,
            error: None,
            apps: apps::list(),
            apps_version: 0,
            app_sizes: None,
            apps_view: AppsView::default(),
            left_tab: LeftTab::Folders,
            removal: Removal::default(),
            rules: Rules::new(),
            recycle_bin: remove::recycle_bin_size(),
            main_view: MainView::Treemap,
            suggest_view: SuggestView::default(),
            dupes_view: DupesView::default(),
        };
        // `RustyDrive --scan C:\` or `--scan D:\Some\Folder` starts scanning at launch.
        let args: Vec<String> = std::env::args().collect();
        if let Some(i) = args.iter().position(|a| a == "--scan")
            && let Some(target) = args.get(i + 1) {
                let is_volume = target.len() <= 3 && target.as_bytes().get(1) == Some(&b':');
                let target = if is_volume {
                    Target::Volume(format!("{}\\", &target[..2]))
                } else {
                    Target::Folder(PathBuf::from(target))
                };
                app.start_scan(target, &cc.egui_ctx);
            }
        app
    }

    fn start_scan(&mut self, target: Target, ctx: &egui::Context) {
        if self.running.is_some() {
            return;
        }
        let progress = Arc::new(Progress::default());
        let p = progress.clone();
        let ctx = ctx.clone();
        let label = match &target {
            Target::Volume(r) => r.clone(),
            Target::Folder(p) => p.display().to_string(),
        };
        let handle = std::thread::spawn(move || {
            let r = match target {
                Target::Volume(root) => scan::scan_volume(&root, &p),
                Target::Folder(path) => scan::scan_folder(&path, &p),
            };
            ctx.request_repaint();
            r
        });
        self.error = None;
        self.running = Some(Running { progress, handle: Some(handle), started: Instant::now(), label });
    }

    fn poll_scan(&mut self, ctx: &egui::Context) {
        let Some(run) = &mut self.running else { return };
        if !run.handle.as_ref().is_some_and(|h| h.is_finished()) {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        let result = run.handle.take().unwrap().join();
        self.running = None;
        match result {
            Ok(Ok(res)) => {
                let mut tree = res.tree;
                tree.sort_children(self.metric);
                self.full_tree = Some(tree);
                self.view_root = ROOT;
                self.selected = Some(ROOT);
                self.tree_view.reset();
                self.apply_filter();
                self.notice = res.fallback_reason;
                self.dupes_view = DupesView::default();
                self.drives = drives::list();
            }
            Ok(Err(e)) => self.error = Some(e),
            Err(_) => self.error = Some("The scan crashed unexpectedly.".into()),
        }
    }

    fn apply(&mut self, actions: Vec<Action>, ctx: &egui::Context) {
        let Some(tree) = &self.tree else { return };
        for a in actions {
            match a {
                Action::Select(n, reveal) => {
                    // Items inside hidden system folders aren't in the displayed tree.
                    if tree.ancestry(n).first() != Some(&ROOT) {
                        continue;
                    }
                    self.selected = Some(n);
                    if reveal {
                        self.tree_view.reveal(tree, n);
                    }
                }
                Action::Zoom(n) => {
                    let n = if tree.node(n).is_dir { n } else { tree.node(n).parent };
                    self.view_root = n;
                    self.selected = Some(n);
                    self.tree_view.reveal(tree, n);
                }
                Action::Explorer(n) => show_in_explorer(&tree.path(n), n == ROOT),
                Action::CopyPath(n) => ctx.copy_text(tree.path(n).display().to_string()),
                Action::Remove(n) => {
                    let path = tree.path(n);
                    let node = tree.node(n);
                    let owner = apps::owner_of(&self.apps, &path)
                        .map(|a| (a.clone(), LeftoverTarget::from_app(a, &self.apps)));
                    let contains = apps::apps_inside(&self.apps, &path).iter().map(|a| a.name.clone()).collect();
                    self.removal.begin_delete(DeleteRequest {
                        path,
                        size: tree.value(n, self.metric),
                        files: node.files,
                        is_dir: node.is_dir,
                        owner,
                        contains,
                    });
                }
                Action::Uninstall(i) => {
                    if let Some(a) = self.apps.get(i) {
                        let size = a
                            .install_dir
                            .as_ref()
                            .and_then(|d| tree.find(d))
                            .map(|n| tree.node(n).alloc)
                            .unwrap_or(a.estimated_size);
                        self.removal.begin_uninstall(a, &self.apps, size);
                    }
                }
                Action::RevealApp(i) => {
                    if let Some(n) = self.apps.get(i).and_then(|a| a.install_dir.as_ref()).and_then(|d| tree.find(d)) {
                        self.view_root = n;
                        self.selected = Some(n);
                        self.tree_view.reveal(tree, n);
                    }
                }
            }
        }
    }

    /// Rebuilds the displayed tree from the full one, hiding system items if needed.
    /// Node ids are shared between the two, so the view and selection carry over.
    fn apply_filter(&mut self) {
        let Some(full) = &self.full_tree else { return };
        let mut tree = full.clone();
        self.hidden_bytes = 0;
        if !self.show_system {
            for n in rustydrive::safety::system_nodes(&tree) {
                if tree.ancestry(n).first() == Some(&ROOT) {
                    self.hidden_bytes += tree.node(n).alloc;
                    tree.remove(n);
                }
            }
        }
        let attached = |n: u32| tree.ancestry(n).first() == Some(&ROOT);
        if !attached(self.view_root) {
            self.view_root = ROOT;
        }
        if let Some(sel) = self.selected
            && !attached(sel)
        {
            self.selected = Some(self.view_root);
        }
        self.tree = Some(tree);
        self.generation += 1;
        self.treemap_cache = None;
        self.largest = None;
        self.app_sizes = None;
        self.tree_view.invalidate();
    }

    /// Syncs the tree with the disk after a removal.
    fn refresh_paths(&mut self, paths: Vec<PathBuf>) {
        let Some(tree) = &mut self.full_tree else { return };
        let mut changed = false;
        for p in paths {
            let Some(node) = tree.find(&p) else { continue };
            if node == ROOT {
                continue;
            }
            if !p.exists() {
                tree.remove(node);
                changed = true;
            } else if tree.node(node).is_dir
                && let Ok((entries, _)) = walk::scan(&p, &Progress::default()) {
                    let sub = Tree::build(entries, p.clone(), ScanSource::Walk, true);
                    tree.graft(node, sub);
                    changed = true;
                }
        }
        if changed {
            self.apply_filter();
        }
    }

    fn app_sizes(&mut self) -> &[(u64, bool)] {
        let key = (self.generation, self.apps_version);
        if self.app_sizes.as_ref().is_none_or(|(k, _)| *k != key) {
            let sizes = self
                .apps
                .iter()
                .map(|a| {
                    let measured = self
                        .tree
                        .as_ref()
                        .zip(a.install_dir.as_ref())
                        .and_then(|(t, d)| t.find(d).map(|n| t.node(n).alloc));
                    match measured {
                        Some(s) => (s, true),
                        None => (a.estimated_size, false),
                    }
                })
                .collect();
            self.app_sizes = Some((key, sizes));
        }
        &self.app_sizes.as_ref().unwrap().1
    }

    fn set_metric(&mut self, m: Metric) {
        if self.metric == m {
            return;
        }
        self.metric = m;
        if let Some(t) = &mut self.full_tree {
            t.sort_children(m);
        }
        if let Some(t) = &mut self.tree {
            t.sort_children(m);
        }
        self.tree_view.invalidate();
    }

    // ------------------------------------------------------------------ panels

    fn toolbar(&mut self, ui: &mut Ui) {
        let scanning = self.running.is_some();
        ui.horizontal(|ui| {
            ui.label(RichText::new("RustyDrive").strong().size(16.0));
            ui.separator();
            let current = self.drives.get(self.drive).map(|d| d.title()).unwrap_or_else(|| "No drives".into());
            ui.add_enabled_ui(!scanning, |ui| {
                egui::ComboBox::from_id_salt("drive").width(240.0).selected_text(current).show_ui(ui, |ui| {
                    for (i, d) in self.drives.iter().enumerate() {
                        let used = d.total.saturating_sub(d.free);
                        let text = format!("{}   —   {} free of {}", d.title(), format_size(d.free), format_size(d.total));
                        ui.selectable_value(&mut self.drive, i, text)
                            .on_hover_text(format!("{} used", format_size(used)));
                    }
                });
                if ui.button("🔍 Scan drive").clicked()
                    && let Some(d) = self.drives.get(self.drive) {
                        let root = d.root.clone();
                        self.start_scan(Target::Volume(root), ui.ctx());
                    }
                if ui.button("📁 Scan folder…").clicked()
                    && let Some(dir) = rfd::FileDialog::new().set_title("Choose a folder to scan").pick_folder() {
                        self.start_scan(Target::Folder(dir), ui.ctx());
                    }
            });
            ui.separator();
            let mut m = self.metric;
            ui.selectable_value(&mut m, Metric::Allocated, "Size on disk")
                .on_hover_text("Space actually used on the drive (accounts for compression and sparse files)");
            ui.selectable_value(&mut m, Metric::Logical, "File size")
                .on_hover_text("Logical length of files, as Explorer's \"Size\" shows it");
            self.set_metric(m);
            ui.separator();
            if ui
                .checkbox(&mut self.show_system, "Show Windows & system files")
                .on_hover_text("Windows, the page and hibernation files, restore points, boot and recovery folders. Hidden by default so the map shows your own data.")
                .changed()
            {
                self.apply_filter();
            }
        });
    }

    fn breadcrumbs(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let Some(tree) = &self.tree else { return };
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let up = ui.add_enabled(self.view_root != ROOT, egui::Button::new("⬆ Up"));
            if up.clicked() {
                actions.push(Action::Zoom(tree.node(self.view_root).parent));
            }
            ui.add_space(6.0);
            let chain = tree.ancestry(self.view_root);
            for (i, &n) in chain.iter().enumerate() {
                if i > 0 {
                    ui.weak("›");
                }
                let last = i + 1 == chain.len();
                let text = RichText::new(tree.name(n));
                let text = if last { text.strong() } else { text };
                if ui.add(egui::Button::new(text).frame(false)).clicked() {
                    actions.push(Action::Zoom(n));
                }
            }
            ui.add_space(10.0);
            ui.weak(format!(
                "{}  ·  {} files",
                format_size(tree.value(self.view_root, self.metric)),
                format_count(tree.node(self.view_root).files)
            ));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = |d: u16| if d == 0 { "Every file".to_string() } else if d == 1 { "1 level".to_string() } else { format!("{d} levels") };
                egui::ComboBox::from_id_salt("detail").selected_text(label(self.detail)).width(96.0).show_ui(ui, |ui| {
                    for d in [1u16, 2, 3, 4, 0] {
                        ui.selectable_value(&mut self.detail, d, label(d));
                    }
                });
                ui.weak("Detail").on_hover_text("How many folder levels the treemap opens. Deeper folders are shown as one block.");
            });
        });
    }

    fn details(&mut self, ui: &mut Ui, actions: &mut Vec<Action>) {
        let Some(tree) = &self.tree else {
            ui.weak("Nothing selected.");
            return;
        };
        let Some(sel) = self.selected else {
            ui.weak("Click something in the treemap or the folder list.");
            return;
        };
        let n = tree.node(sel);
        let metric = self.metric;
        ui.add(egui::Label::new(RichText::new(tree.name(sel)).heading()).wrap());
        let path = tree.path(sel);
        ui.add(egui::Label::new(RichText::new(path.display().to_string()).small().weak()).wrap());
        ui.add_space(6.0);

        egui::Grid::new("details_grid").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
            ui.weak("Type");
            ui.label(if n.is_dir { "Folder".to_string() } else { n.kind.label().to_string() });
            ui.end_row();
            ui.weak("Size on disk");
            ui.label(format!("{}{}", format_size(n.alloc), if tree.alloc_estimated { " (est.)" } else { "" }));
            ui.end_row();
            ui.weak("File size");
            ui.label(format_size(n.size));
            ui.end_row();
            if n.is_dir {
                ui.weak("Contains");
                ui.label(format!("{} files, {} folders", format_count(n.files), format_count(n.dirs)));
                ui.end_row();
            }
            if sel != ROOT {
                let p = tree.value(n.parent, metric).max(1);
                let r = tree.value(ROOT, metric).max(1);
                let v = tree.value(sel, metric);
                ui.weak("Share");
                ui.label(format!(
                    "{:.1}% of parent, {:.1}% of scan",
                    v as f64 * 100.0 / p as f64,
                    v as f64 * 100.0 / r as f64
                ));
                ui.end_row();
            }
        });

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Show in Explorer").clicked() {
                actions.push(Action::Explorer(sel));
            }
            if ui.button("Copy path").clicked() {
                actions.push(Action::CopyPath(sel));
            }
            if n.is_dir && sel != self.view_root && ui.button("Zoom treemap here").clicked() {
                actions.push(Action::Zoom(sel));
            }
        });
        ui.add_space(4.0);
        match self.rules.check(&path) {
            Ok(()) => {
                let b = egui::Button::new(RichText::new("🗑 Remove…").color(Color32::WHITE)).fill(Color32::from_rgb(150, 50, 45));
                if ui.add(b).on_hover_text("Recycle Bin or permanent delete, with a confirmation (Delete key)").clicked() {
                    actions.push(Action::Remove(sel));
                }
            }
            Err(why) => {
                ui.add_enabled(false, egui::Button::new("🗑 Remove…"));
                ui.label(RichText::new(format!("Can't be removed: {why}.")).small().color(Color32::from_rgb(220, 140, 110)));
            }
        }
        if let Some(i) = apps::owner_of(&self.apps, &path).and_then(|o| self.apps.iter().position(|a| std::ptr::eq(a, o))) {
            ui.add_space(6.0);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.label(RichText::new(format!("Part of the installed program {}", self.apps[i].name)).strong());
                ui.weak("Uninstall it to remove the program and everything it left behind.");
                if ui.button(format!("Uninstall {}…", self.apps[i].name)).clicked() {
                    actions.push(Action::Uninstall(i));
                }
            });
        } else if n.is_dir {
            let inside = apps::apps_inside(&self.apps, &path);
            if !inside.is_empty() {
                ui.add_space(6.0);
                let names: Vec<&str> = inside.iter().map(|a| a.name.as_str()).collect();
                ui.label(RichText::new(format!("Contains installed programs: {}", names.join(", "))).small().weak());
            }
        }

        if n.is_dir {
            ui.add_space(10.0);
            ui.separator();
            ui.label(RichText::new("Largest files in here").strong());
            let key = (self.generation, sel, metric);
            if self.largest.as_ref().is_none_or(|l| (l.0, l.1, l.2) != key) {
                let list = tree.largest_files(sel, LARGEST_FILES, metric);
                self.largest = Some((key.0, key.1, key.2, list));
            }
            let list = &self.largest.as_ref().unwrap().3;
            egui::ScrollArea::vertical().id_salt("largest").auto_shrink([false, false]).show(ui, |ui| {
                for &f in list {
                    let text = format!("{:>9}   {}", format_size(tree.value(f, metric)), tree.name(f));
                    let resp = ui
                        .add(egui::Button::new(RichText::new(text).monospace().size(12.0)).frame(false).truncate())
                        .on_hover_text(tree.path(f).display().to_string());
                    if resp.clicked() {
                        actions.push(Action::Select(f, true));
                    }
                    if resp.double_clicked() {
                        actions.push(Action::Zoom(f));
                    }
                }
            });
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if let Some(t) = &self.tree {
                let root = t.node(ROOT);
                let how = match t.source {
                    ScanSource::Mft => "NTFS MFT",
                    ScanSource::Walk => "directory walk",
                };
                ui.weak(format!(
                    "{} scanned via {how} in {:.1}s  ·  {} files  ·  {} folders  ·  {} on disk",
                    t.root_path.display(),
                    t.scan_time.as_secs_f32(),
                    format_count(root.files),
                    format_count(root.dirs),
                    format_size(root.alloc),
                ));
                if self.hidden_bytes > 0 {
                    ui.weak(format!("·  {} of Windows & system files hidden", format_size(self.hidden_bytes)));
                }
                if t.unreadable > 0 {
                    ui.weak(format!("·  {} folders unreadable", format_count(t.unreadable)));
                }
                if let Some((total, free)) = drives::space(&t.root_path.to_string_lossy()) {
                    ui.weak(format!("·  drive: {} free of {}", format_size(free), format_size(total)));
                }
            } else {
                ui.weak("Ready");
            }
            if let Some(n) = &self.notice {
                ui.colored_label(Color32::from_rgb(230, 180, 80), format!("⚠ {n}"));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some((size, count)) = self.recycle_bin
                    && count > 0
                {
                    if ui.small_button("Empty…").clicked() {
                        self.removal.begin_empty_bin();
                    }
                    ui.weak(format!("Recycle Bin: {} ({} items)", format_size(size), format_count(count)));
                }
            });
        });
    }

    fn progress_screen(&mut self, ui: &mut Ui) {
        let Some(run) = &self.running else { return };
        let done = run.progress.done.load(Ordering::Relaxed);
        let total = run.progress.total.load(Ordering::Relaxed);
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.35);
            ui.heading(format!("Scanning {}", run.label));
            ui.add_space(8.0);
            ui.label(run.progress.phase());
            ui.add_space(8.0);
            let bar = if total > 0 {
                egui::ProgressBar::new(done as f32 / total as f32).show_percentage()
            } else {
                egui::ProgressBar::new(0.0).animate(true)
            };
            ui.add(bar.desired_width(420.0));
            ui.add_space(6.0);
            let unit = if total > 0 { "records" } else { "items" };
            ui.weak(format!("{} {unit}  ·  {:.1}s", format_count(done), run.started.elapsed().as_secs_f32()));
            ui.add_space(10.0);
            if ui.button("Cancel").clicked() {
                run.progress.cancel.store(true, Ordering::Relaxed);
            }
        });
    }

    fn welcome(&self, ui: &mut Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.22);
            ui.add(egui::Image::new(&self.logo).fit_to_exact_size(egui::vec2(128.0, 128.0)));
            ui.add_space(14.0);
            ui.heading("See what is filling your drive");
            ui.add_space(8.0);
            ui.label("Pick a drive above and press Scan drive, or scan a single folder.");
            ui.weak("NTFS drives are read straight from the Master File Table, which takes seconds.");
            if let Some(e) = &self.error {
                ui.add_space(14.0);
                ui.colored_label(Color32::from_rgb(240, 110, 100), e);
            }
        });
    }

    fn legend(ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            for k in Kind::ALL.iter().skip(1) {
                let c = k.rgb();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                    ui.painter().rect_filled(r, 2.0, Color32::from_rgb(c[0], c[1], c[2]));
                    ui.small(k.label());
                });
            }
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_scan(&ctx);
        let mut actions = Vec::new();

        // Backspace / Alt+Up: one level up in the treemap.
        if let Some(tree) = &self.tree
            && self.view_root != ROOT
            && !ctx.egui_wants_keyboard_input()
        {
            let up = ctx.input(|i| i.key_pressed(egui::Key::Backspace) || (i.modifiers.alt && i.key_pressed(egui::Key::ArrowUp)));
            if up {
                actions.push(Action::Zoom(tree.node(self.view_root).parent));
            }
        }

        // Delete: remove the selected item (through the confirmation dialog).
        if let Some(sel) = self.selected
            && self.tree.is_some()
            && self.main_view == MainView::Treemap
            && !self.removal.is_open()
            && !ctx.egui_wants_keyboard_input()
            && ctx.input(|i| i.key_pressed(egui::Key::Delete))
        {
            actions.push(Action::Remove(sel));
        }

        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(4.0);
            self.toolbar(ui);
            ui.add_space(2.0);
        });
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.add_space(2.0);
            self.status_bar(ui);
            ui.add_space(2.0);
        });

        let show_tree = self.tree.is_some() && self.running.is_none();
        if show_tree {
            egui::Panel::left("folders").resizable(true).default_size(380.0).min_size(240.0).show(ui, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.left_tab, LeftTab::Folders, RichText::new("Folders").strong());
                    let apps_label = format!("Installed apps ({})", self.apps.len());
                    ui.selectable_value(&mut self.left_tab, LeftTab::Apps, RichText::new(apps_label).strong());
                });
                ui.add_space(2.0);
                match self.left_tab {
                    LeftTab::Folders => {
                        let tree = self.tree.as_ref().unwrap();
                        let out = self.tree_view.show(ui, tree, self.metric, self.selected);
                        if let Some(n) = out.selected {
                            actions.push(Action::Select(n, false));
                        }
                        if let Some(n) = out.zoom {
                            actions.push(Action::Zoom(n));
                        }
                    }
                    LeftTab::Apps => {
                        let sizes = self.app_sizes().to_vec();
                        match apps_view::show(&mut self.apps_view, ui, &self.apps, &sizes) {
                            Some(apps_view::Action::Reveal(i)) => actions.push(Action::RevealApp(i)),
                            Some(apps_view::Action::Uninstall(i)) => actions.push(Action::Uninstall(i)),
                            None => {}
                        }
                    }
                }
            });
            egui::Panel::right("details").resizable(true).default_size(330.0).min_size(260.0).show(ui, |ui| {
                ui.add_space(6.0);
                self.details(ui, &mut actions);
            });
        }

        egui::CentralPanel::default_margins().show(ui, |ui| {
            if self.running.is_some() {
                self.progress_screen(ui);
                return;
            }
            if self.tree.is_none() {
                self.welcome(ui);
                return;
            }
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.main_view, MainView::Treemap, RichText::new("▦ Treemap").strong());
                ui.selectable_value(&mut self.main_view, MainView::Suggestions, RichText::new("💡 Cleanup suggestions").strong());
                let dl = if self.dupes_view.is_running() { "⧉ Duplicates (searching…)" } else { "⧉ Duplicates" };
                ui.selectable_value(&mut self.main_view, MainView::Duplicates, RichText::new(dl).strong());
            });
            ui.separator();
            if self.main_view != MainView::Treemap {
                // Suggestions and duplicates look everywhere, including system areas (Temp, update cache).
                let full = self.full_tree.as_ref().unwrap();
                let out = match self.main_view {
                    MainView::Suggestions => self.suggest_view.show(ui, full, self.generation, self.metric, &self.rules),
                    _ => self.dupes_view.show(ui, full, self.generation, self.view_root),
                };
                match out {
                    Some(cleanup_view::Out::Select(n)) => actions.push(Action::Select(n, true)),
                    Some(cleanup_view::Out::Delete(req)) => self.removal.begin_bulk(req),
                    None => {}
                }
                return;
            }
            self.breadcrumbs(ui, &mut actions);
            ui.add_space(4.0);
            let legend_h = 22.0;
            let size = ui.available_size() - egui::vec2(0.0, legend_h);
            let tree = self.tree.as_ref().unwrap();
            let out = ui
                .allocate_ui(size, |ui| {
                    treemap_view::show(
                        ui,
                        tree,
                        self.generation,
                        self.view_root,
                        self.metric,
                        self.detail,
                        self.selected,
                        &mut self.treemap_cache,
                        &mut self.menu_node,
                    )
                })
                .inner;
            if let Some(n) = out.clicked {
                actions.push(Action::Select(n, true));
            }
            if let Some(n) = out.double_clicked
                && tree.node(n).is_dir {
                    actions.push(Action::Zoom(n));
                }
            match out.menu {
                Some(MenuAction::Zoom(n)) => actions.push(Action::Zoom(n)),
                Some(MenuAction::Explorer(n)) => actions.push(Action::Explorer(n)),
                Some(MenuAction::CopyPath(n)) => actions.push(Action::CopyPath(n)),
                Some(MenuAction::Remove(n)) => actions.push(Action::Remove(n)),
                None => {}
            }
            Self::legend(ui);
        });

        self.apply(actions, &ctx);

        self.removal.show(&ctx);
        let changed = std::mem::take(&mut self.removal.changed_paths);
        if !changed.is_empty() {
            self.refresh_paths(changed);
            self.dupes_view.prune();
        }
        if std::mem::take(&mut self.removal.apps_changed) {
            self.apps = apps::list();
            self.apps_version += 1;
        }
        if std::mem::take(&mut self.removal.bin_changed) {
            self.recycle_bin = remove::recycle_bin_size();
        }
    }
}

fn show_in_explorer(path: &Path, is_root: bool) {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new("explorer.exe");
    if is_root || path.parent().is_none() {
        cmd.arg(path);
    } else {
        cmd.raw_arg(format!("/select,\"{}\"", path.display()));
    }
    let _ = cmd.spawn();
}
