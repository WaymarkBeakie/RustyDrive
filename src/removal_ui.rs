//! Modal dialogs for deleting, uninstalling and leftover cleanup.

use rustydrive::apps::{InstalledApp, Uninstaller};
use rustydrive::leftovers::{self, Category, Confidence, Leftover, Report, Target};
use rustydrive::bulk::{self, BulkItem, BulkReport};
use rustydrive::remove::{self, DeleteStats};
use rustydrive::safety::Rules;
use rustydrive::{format_count, format_size};
use eframe::egui::{self, Color32, Id, RichText, Ui};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A background job with a status line.
struct Task<T> {
    handle: Option<JoinHandle<T>>,
    status: Arc<Mutex<String>>,
    started: Instant,
}

impl<T: Send + 'static> Task<T> {
    fn spawn(ctx: &egui::Context, f: impl FnOnce(&dyn Fn(&str)) -> T + Send + 'static) -> Task<T> {
        let status = Arc::new(Mutex::new(String::new()));
        let s = status.clone();
        let ctx = ctx.clone();
        let handle = std::thread::spawn(move || {
            let report = |msg: &str| *s.lock().unwrap() = msg.to_string();
            let r = f(&report);
            ctx.request_repaint();
            r
        });
        Task { handle: Some(handle), status, started: Instant::now() }
    }

    fn try_take(&mut self) -> Option<T> {
        if self.handle.as_ref().is_some_and(|h| h.is_finished()) {
            self.handle.take().unwrap().join().ok()
        } else {
            None
        }
    }

    fn status(&self) -> String {
        self.status.lock().unwrap().clone()
    }
}

pub struct DeleteRequest {
    pub path: PathBuf,
    pub size: u64,
    pub files: u64,
    pub is_dir: bool,
    /// Installed app whose folder holds this item, and its leftover search target.
    pub owner: Option<(InstalledApp, Target)>,
    /// Installed apps inside this folder.
    pub contains: Vec<String>,
}

/// Several files/folders at once (cleanup suggestions, duplicate copies).
pub struct BulkRequest {
    pub title: String,
    pub items: Vec<BulkItem>,
    /// Shown above the list.
    pub note: String,
}

struct DeleteOutcome {
    path: PathBuf,
    error: Option<String>,
    still_exists: bool,
}

enum Step {
    Idle,
    ConfirmDelete { req: DeleteRequest, blocked: Option<String>, permanent: bool, find_leftovers: bool },
    Deleting { task: Task<DeleteOutcome>, find_leftovers: bool },
    DeleteDone { outcome: DeleteOutcome },
    ConfirmUninstall { app: InstalledApp, target: Target, size: u64 },
    Uninstalling { app: InstalledApp, target: Target, runner: Option<Uninstaller>, error: Option<String>, started: Instant, last_check: Instant, installed: bool },
    Scanning { title: String, task: Task<Vec<Leftover>> },
    Review { title: String, items: Vec<Leftover>, checked: Vec<bool>, permanent: bool, confirmed: bool },
    Cleaning { title: String, task: Task<Report> },
    Report { title: String, report: Report, reboot: Option<String> },
    ConfirmEmptyBin { size: u64, count: u64 },
    ConfirmBulk { req: BulkRequest, permanent: bool },
    BulkDeleting { task: Task<BulkReport>, progress: Arc<std::sync::atomic::AtomicUsize>, total: usize },
    BulkDone { report: BulkReport },
    Message { title: String, text: String },
}

pub struct Removal {
    step: Step,
    /// Paths changed on disk; the app rescans them in its tree.
    pub changed_paths: Vec<PathBuf>,
    /// The installed-apps list should be reloaded.
    pub apps_changed: bool,
    /// The Recycle Bin size should be re-read.
    pub bin_changed: bool,
}

impl Default for Removal {
    fn default() -> Self {
        Removal { step: Step::Idle, changed_paths: Vec::new(), apps_changed: false, bin_changed: false }
    }
}

impl Removal {
    pub fn is_open(&self) -> bool {
        !matches!(self.step, Step::Idle)
    }

    pub fn begin_delete(&mut self, req: DeleteRequest) {
        let blocked = Rules::new().check(&req.path).err();
        self.step = Step::ConfirmDelete { req, blocked, permanent: false, find_leftovers: false };
    }

    pub fn begin_uninstall(&mut self, app: &InstalledApp, all: &[InstalledApp], size: u64) {
        // Captured now: the uninstaller removes the registry entry this is built from.
        let target = Target::from_app(app, all);
        self.step = Step::ConfirmUninstall { app: app.clone(), target, size };
    }

    pub fn begin_bulk(&mut self, req: BulkRequest) {
        self.step = Step::ConfirmBulk { req, permanent: false };
    }

    pub fn begin_empty_bin(&mut self) {
        let (size, count) = remove::recycle_bin_size().unwrap_or((0, 0));
        self.step = Step::ConfirmEmptyBin { size, count };
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.is_open() {
            return;
        }
        let mut next: Option<Step> = None;
        let mut close = false;
        let busy = matches!(self.step, Step::Deleting { .. } | Step::BulkDeleting { .. } | Step::Scanning { .. } | Step::Cleaning { .. } | Step::Uninstalling { .. });
        if busy {
            ctx.request_repaint_after(Duration::from_millis(200));
        }

        let resp = egui::Modal::new(Id::unique("removal_modal")).show(ctx, |ui| {
            ui.set_width(640.0);
            ui.set_max_height(ctx.content_rect().height() * 0.85);
            match &mut self.step {
                Step::Idle => {}
                Step::ConfirmDelete { req, blocked, permanent, find_leftovers } => {
                    confirm_delete(ui, req, blocked, permanent, find_leftovers, &mut next, &mut close, ctx)
                }
                Step::Deleting { task, find_leftovers } => {
                    busy_view(ui, "Removing…", &task.status(), task.started);
                    if let Some(outcome) = task.try_take() {
                        self.changed_paths.push(outcome.path.clone());
                        self.bin_changed = true;
                        if outcome.error.is_none() && !outcome.still_exists && *find_leftovers {
                            let target = Target::from_folder(&outcome.path);
                            let title = format!("Leftovers related to \"{}\"", target.name);
                            next = Some(scan_step(ctx, title, target));
                        } else {
                            next = Some(Step::DeleteDone { outcome });
                        }
                    }
                }
                Step::DeleteDone { outcome } => {
                    delete_done(ui, outcome, &mut close);
                }
                Step::ConfirmUninstall { app, target, size } => {
                    confirm_uninstall(ui, app, target, *size, &mut next, &mut close, ctx);
                }
                Step::Uninstalling { app, target, runner, error, started, last_check, installed } => {
                    if last_check.elapsed() > Duration::from_millis(700) {
                        *installed = app.still_installed();
                        *last_check = Instant::now();
                    }
                    let running = runner.as_ref().is_some_and(|r| r.running());
                    let tracked = runner.as_ref().is_some_and(|r| !r.untracked);
                    ui.heading(format!("Uninstalling {}", app.name));
                    ui.add_space(6.0);
                    if let Some(e) = error {
                        ui.colored_label(Color32::from_rgb(240, 110, 100), format!("The uninstaller could not be started: {e}"));
                        ui.label("You can still search for and remove what the app left behind.");
                    } else if running {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("The app's own uninstaller is running. Follow the steps in its window.");
                        });
                        ui.weak(format!("{:.0}s", started.elapsed().as_secs_f32()));
                    } else if !*installed {
                        self.apps_changed = true;
                        next = Some(scan_step(ctx, format!("Leftovers from {}", app.name), target.clone()));
                    } else if tracked && started.elapsed() > Duration::from_secs(2) {
                        ui.label("The uninstaller has closed, but the app is still listed as installed.");
                        ui.weak("It may have been cancelled, may need a restart, or may still be finishing in the background.");
                    } else {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Waiting for the uninstaller to finish. Follow the steps in its window.");
                        });
                    }
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.button("Search for leftovers now").clicked() {
                            self.apps_changed = true;
                            next = Some(scan_step(ctx, format!("Leftovers from {}", app.name), target.clone()));
                        }
                        if ui.button("Close").clicked() {
                            self.apps_changed = true;
                            close = true;
                        }
                    });
                }
                Step::Scanning { title, task } => {
                    busy_view(ui, title, &task.status(), task.started);
                    if let Some(items) = task.try_take() {
                        if items.is_empty() {
                            next = Some(Step::Message {
                                title: title.clone(),
                                text: "Nothing was left behind. No related folders, registry entries, services, tasks or shortcuts were found.".into(),
                            });
                        } else {
                            let checked = items.iter().map(|l| l.confidence == Confidence::High).collect();
                            next = Some(Step::Review { title: title.clone(), items, checked, permanent: false, confirmed: false });
                        }
                    }
                }
                Step::Review { title, items, checked, permanent, confirmed } => {
                    review(ui, title, items, checked, permanent, confirmed, &mut next, &mut close, ctx);
                }
                Step::Cleaning { title, task } => {
                    busy_view(ui, title, &task.status(), task.started);
                    if let Some(report) = task.try_take() {
                        for o in &report.outcomes {
                            if let leftovers::Item::Path(p) = &o.item.item {
                                self.changed_paths.push(p.clone());
                            }
                        }
                        self.apps_changed = true;
                        self.bin_changed = true;
                        next = Some(Step::Report { title: title.clone(), report, reboot: None });
                    }
                }
                Step::Report { title, report, reboot } => report_view(ui, title, report, reboot, &mut close),
                Step::ConfirmEmptyBin { size, count } => {
                    ui.heading("Empty the Recycle Bin?");
                    ui.add_space(6.0);
                    ui.label(format!(
                        "This permanently deletes {} items ({}) from the Recycle Bins on all drives. It cannot be undone.",
                        format_count(*count),
                        format_size(*size)
                    ));
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        let b = egui::Button::new(RichText::new("Empty Recycle Bin").color(Color32::WHITE)).fill(Color32::from_rgb(170, 50, 45));
                        if ui.add(b).clicked() {
                            let text = match remove::empty_recycle_bin() {
                                Ok(()) => format!("Freed {}.", format_size(*size)),
                                Err(e) => format!("Could not empty the Recycle Bin: {e}"),
                            };
                            self.bin_changed = true;
                            next = Some(Step::Message { title: "Recycle Bin".into(), text });
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                }
                Step::ConfirmBulk { req, permanent } => {
                    if let Some(s) = confirm_bulk(ui, req, permanent, &mut close, ctx) {
                        next = Some(s);
                    }
                }
                Step::BulkDeleting { task, progress, total } => {
                    let done = progress.load(std::sync::atomic::Ordering::Relaxed);
                    ui.heading("Removing…");
                    ui.add_space(8.0);
                    ui.add(egui::ProgressBar::new(done as f32 / (*total).max(1) as f32).text(format!("{done} / {total}")));
                    ui.add(egui::Label::new(RichText::new(task.status()).small().weak()).truncate());
                    if let Some(mut report) = task.try_take() {
                        self.bin_changed = true;
                        self.changed_paths.append(&mut report.touched);
                        next = Some(Step::BulkDone { report });
                    }
                }
                Step::BulkDone { report } => {
                    ui.heading(if report.failed.is_empty() { "Done" } else { "Done, with some items skipped" });
                    ui.add_space(4.0);
                    ui.label(format!(
                        "Removed {} items ({}){}.",
                        format_count(report.removed),
                        format_size(report.freed),
                        if report.permanent { "" } else { ", moved to the Recycle Bin. Empty it to free the space" }
                    ));
                    if !report.failed.is_empty() {
                        ui.add_space(6.0);
                        ui.label(format!("{} items were not removed:", report.failed.len()));
                        egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
                            for (p, why) in &report.failed {
                                ui.add(egui::Label::new(RichText::new(p.display().to_string()).monospace().size(12.0)).truncate());
                                ui.label(RichText::new(why).small().color(Color32::from_rgb(240, 160, 90)));
                            }
                        });
                        ui.weak("Files in use by a running program can't be deleted; close it and try again.");
                    }
                    ui.add_space(10.0);
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                }
                Step::Message { title, text } => {
                    ui.heading(title.as_str());
                    ui.add_space(6.0);
                    ui.label(text.as_str());
                    ui.add_space(12.0);
                    if ui.button("OK").clicked() {
                        close = true;
                    }
                }
            }
        });

        // Esc / click outside closes, except while work is running.
        if resp.should_close() && !busy && !matches!(self.step, Step::Review { .. }) {
            close = true;
        }
        if let Some(n) = next {
            self.step = n;
        } else if close {
            self.step = Step::Idle;
        }
    }
}

fn confirm_bulk(ui: &mut Ui, req: &mut BulkRequest, permanent: &mut bool, close: &mut bool, ctx: &egui::Context) -> Option<Step> {
    let total: u64 = req.items.iter().map(|i| i.size).sum();
    let dupes = req.items.iter().filter(|i| i.keep.is_some()).count();
    ui.heading(req.title.as_str());
    ui.add_space(4.0);
    ui.label(format!("{} items, {}", format_count(req.items.len() as u64), format_size(total)));
    if !req.note.is_empty() {
        ui.weak(req.note.as_str());
    }
    ui.add_space(6.0);
    egui::ScrollArea::vertical().max_height(260.0).auto_shrink([false, true]).show_rows(ui, 16.0, req.items.len(), |ui, range| {
        for i in &req.items[range] {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{:>9}", format_size(i.size))).monospace().size(12.0));
                ui.add(egui::Label::new(RichText::new(i.path.display().to_string()).monospace().size(12.0)).truncate())
                    .on_hover_text(match &i.keep {
                        Some(k) => format!("{}\nkeeping the identical copy at\n{}", i.path.display(), k.display()),
                        None => i.path.display().to_string(),
                    });
            });
        }
    });
    ui.add_space(6.0);
    if dupes > 0 {
        ui.label(RichText::new("Before each copy is deleted, it is compared byte-for-byte with the copy that stays. If they differ, or the kept copy is missing, it is skipped.").small());
    }
    ui.radio_value(permanent, false, "Move to the Recycle Bin (can be restored)");
    ui.radio_value(permanent, true, "Delete permanently (frees space now, cannot be undone)");
    ui.add_space(10.0);
    let mut next = None;
    ui.horizontal(|ui| {
        let label = if *permanent { "Delete permanently" } else { "Move to Recycle Bin" };
        if danger_button(ui, label, !req.items.is_empty()) {
            let items = std::mem::take(&mut req.items);
            let total = items.len();
            let perm = *permanent;
            let progress = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let p2 = progress.clone();
            let task = Task::spawn(ctx, move |status| bulk::delete(items, perm, &p2, status));
            next = Some(Step::BulkDeleting { task, progress, total });
        }
        if ui.button("Cancel").clicked() {
            *close = true;
        }
    });
    next
}

fn scan_step(ctx: &egui::Context, title: String, target: Target) -> Step {
    let task = Task::spawn(ctx, move |status| leftovers::find(&target, status));
    Step::Scanning { title, task }
}

fn busy_view(ui: &mut Ui, title: &str, status: &str, started: Instant) {
    ui.heading(title);
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label(if status.is_empty() { "Working…" } else { status });
    });
    ui.weak(format!("{:.0}s", started.elapsed().as_secs_f32()));
}

fn danger_button(ui: &mut Ui, text: &str, enabled: bool) -> bool {
    let b = egui::Button::new(RichText::new(text).color(Color32::WHITE).strong()).fill(Color32::from_rgb(170, 50, 45));
    ui.add_enabled(enabled, b).clicked()
}

#[allow(clippy::too_many_arguments)]
fn confirm_delete(
    ui: &mut Ui,
    req: &DeleteRequest,
    blocked: &Option<String>,
    permanent: &mut bool,
    find_leftovers: &mut bool,
    next: &mut Option<Step>,
    close: &mut bool,
    ctx: &egui::Context,
) {
    let what = if req.is_dir { "folder" } else { "file" };
    ui.heading(format!("Remove this {what}?"));
    ui.add_space(4.0);
    ui.add(egui::Label::new(RichText::new(req.path.display().to_string()).monospace()).wrap());
    ui.label(if req.is_dir {
        format!("{} · {} files", format_size(req.size), format_count(req.files))
    } else {
        format_size(req.size)
    });
    ui.add_space(8.0);

    if let Some(why) = blocked {
        ui.colored_label(Color32::from_rgb(240, 110, 100), format!("This can't be removed: {why}."));
        ui.add_space(10.0);
        if ui.button("Close").clicked() {
            *close = true;
        }
        return;
    }
    if let Some((app, target)) = &req.owner {
        egui::Frame::group(ui.style()).fill(Color32::from_rgb(60, 50, 25)).show(ui, |ui| {
            ui.label(RichText::new(format!("This belongs to the installed program \"{}\".", app.name)).strong());
            ui.label("Deleting its files directly can leave the program broken, still listed in Installed apps, and leave its settings behind. Uninstalling removes it properly and then searches for leftovers.");
            if ui.button(format!("Uninstall {} instead…", app.name)).clicked() {
                *next = Some(Step::ConfirmUninstall { app: app.clone(), target: target.clone(), size: req.size });
            }
        });
        ui.add_space(8.0);
    }
    if !req.contains.is_empty() {
        egui::Frame::group(ui.style()).fill(Color32::from_rgb(60, 50, 25)).show(ui, |ui| {
            ui.label(RichText::new("This folder contains installed programs:").strong());
            ui.label(req.contains.join(", "));
            ui.label("Consider uninstalling them from the Apps tab first.");
        });
        ui.add_space(8.0);
    }

    ui.radio_value(permanent, false, "Move to the Recycle Bin (can be restored)");
    ui.radio_value(permanent, true, "Delete permanently (frees space now, cannot be undone)");
    if !*permanent {
        ui.weak("    The space is freed when the Recycle Bin is emptied.");
    }
    if req.is_dir {
        ui.add_space(4.0);
        ui.checkbox(find_leftovers, "Afterwards, search for settings, registry entries and shortcuts related to this folder");
    }
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        let label = if *permanent { "Delete permanently" } else { "Move to Recycle Bin" };
        if danger_button(ui, label, true) {
            let path = req.path.clone();
            let perm = *permanent;
            let task = Task::spawn(ctx, move |status| {
                status(&format!("Removing {}", path.display()));
                let error = if perm {
                    let mut stats = DeleteStats::default();
                    remove::delete_permanently(&path, &mut stats);
                    (!stats.failed.is_empty()).then(|| {
                        format!(
                            "{} items could not be removed, e.g. {} ({})",
                            stats.failed.len(),
                            stats.failed[0].0.display(),
                            stats.failed[0].1
                        )
                    })
                } else {
                    remove::recycle(std::slice::from_ref(&path)).err()
                };
                let still_exists = path.exists();
                DeleteOutcome { path, error, still_exists }
            });
            *next = Some(Step::Deleting { task, find_leftovers: *find_leftovers });
        }
        if ui.button("Cancel").clicked() {
            *close = true;
        }
    });
}

fn delete_done(ui: &mut Ui, o: &mut DeleteOutcome, close: &mut bool) {
    match (&o.error, o.still_exists) {
        (None, false) => {
            ui.heading("Removed");
            ui.label(o.path.display().to_string());
        }
        (err, _) => {
            ui.heading("Not everything could be removed");
            ui.label(o.path.display().to_string());
            if let Some(e) = err {
                ui.colored_label(Color32::from_rgb(240, 160, 90), e);
            }
            ui.weak("Files in use by a running program can't be deleted. Close the program and try again, or schedule the rest for deletion when Windows next restarts.");
            if o.still_exists && ui.button("Delete the rest at next restart").clicked() {
                o.error = Some(match remove::delete_at_reboot(&o.path) {
                    Ok(n) => format!("{n} items will be deleted when Windows restarts."),
                    Err(e) => e,
                });
            }
        }
    }
    ui.add_space(12.0);
    if ui.button("Close").clicked() {
        *close = true;
    }
}

fn confirm_uninstall(
    ui: &mut Ui,
    app: &InstalledApp,
    target: &Target,
    size: u64,
    next: &mut Option<Step>,
    close: &mut bool,
    ctx: &egui::Context,
) {
    ui.heading(format!("Uninstall {}?", app.name));
    ui.add_space(4.0);
    egui::Grid::new("uninstall_info").num_columns(2).spacing([14.0, 3.0]).show(ui, |ui| {
        if !app.publisher.is_empty() {
            ui.weak("Publisher");
            ui.label(&app.publisher);
            ui.end_row();
        }
        if !app.version.is_empty() {
            ui.weak("Version");
            ui.label(&app.version);
            ui.end_row();
        }
        ui.weak("Folder");
        ui.label(app.install_dir.as_ref().map(|d| d.display().to_string()).unwrap_or_else(|| "unknown".into()));
        ui.end_row();
        if size > 0 {
            ui.weak("Size");
            ui.label(format_size(size));
            ui.end_row();
        }
    });
    ui.add_space(8.0);
    ui.label(RichText::new("What happens").strong());
    ui.label("1. The program's own uninstaller runs. Follow its window.");
    ui.label("2. RustyDrive searches for anything left behind: folders in Program Files, AppData and ProgramData, registry keys, services, scheduled tasks, shortcuts, startup entries and firewall rules.");
    ui.label("3. You review that list and choose what to remove. Registry entries are backed up first.");
    if !target.contains_apps.is_empty() {
        ui.add_space(6.0);
        ui.colored_label(
            Color32::from_rgb(240, 180, 80),
            format!("Its folder also contains: {}. Those won't be ticked for removal.", target.contains_apps.join(", ")),
        );
    }
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        let can_run = app.uninstall_cmd.is_some();
        if danger_button(ui, "Run uninstaller", can_run) {
            let (runner, error) = match Uninstaller::start(app.uninstall_cmd.as_deref().unwrap_or_default()) {
                Ok(r) => (Some(r), None),
                Err(e) => (None, Some(e)),
            };
            *next = Some(Step::Uninstalling {
                app: app.clone(),
                target: target.clone(),
                runner,
                error,
                started: Instant::now(),
                last_check: Instant::now(),
                installed: true,
            });
        }
        if ui
            .button("Skip uninstaller, find leftovers only")
            .on_hover_text("For programs whose uninstaller is missing or broken")
            .clicked()
        {
            *next = Some(scan_step(ctx, format!("Leftovers from {}", app.name), target.clone()));
        }
        if ui.button("Cancel").clicked() {
            *close = true;
        }
    });
    if app.uninstall_cmd.is_none() {
        ui.weak("This program doesn't register an uninstaller.");
    }
}

#[allow(clippy::too_many_arguments)]
fn review(
    ui: &mut Ui,
    title: &str,
    items: &mut [Leftover],
    checked: &mut [bool],
    permanent: &mut bool,
    confirmed: &mut bool,
    next: &mut Option<Step>,
    close: &mut bool,
    ctx: &egui::Context,
) {
    ui.heading(title);
    ui.label(format!("Found {} items. Ticked items will be removed; nothing is removed until you press the button below.", items.len()));
    ui.horizontal(|ui| {
        if ui.small_button("Tick confident matches only").clicked() {
            for (c, l) in checked.iter_mut().zip(items.iter()) {
                *c = l.confidence == Confidence::High;
            }
        }
        if ui.small_button("Untick all").clicked() {
            checked.iter_mut().for_each(|c| *c = false);
        }
    });
    ui.add_space(4.0);

    let footer_h = 150.0;
    egui::ScrollArea::vertical()
        .max_height((ui.available_height() - footer_h).max(200.0))
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let mut last: Option<Category> = None;
            for (i, l) in items.iter().enumerate() {
                if last != Some(l.category) {
                    ui.add_space(6.0);
                    ui.label(RichText::new(l.category.label()).strong().size(14.0));
                    last = Some(l.category);
                }
                ui.horizontal(|ui| {
                    ui.checkbox(&mut checked[i], "");
                    let (txt, col) = match l.confidence {
                        Confidence::High => ("sure", Color32::from_rgb(90, 190, 120)),
                        Confidence::Medium => ("likely", Color32::from_rgb(230, 180, 70)),
                        Confidence::Low => ("check", Color32::from_rgb(230, 120, 90)),
                    };
                    ui.label(RichText::new(txt).small().color(col)).on_hover_text(match l.confidence {
                        Confidence::High => "Matched by the install folder or an exact name",
                        Confidence::Medium => "Matched by a similar name; check it really belongs to this app",
                        Confidence::Low => "Weak match; only tick it if you're sure",
                    });
                    ui.vertical(|ui| {
                        ui.add(egui::Label::new(RichText::new(l.display()).monospace().size(12.0)).truncate())
                            .on_hover_text(l.display());
                        let size = if l.size > 0 { format!("{}  ·  ", format_size(l.size)) } else { String::new() };
                        ui.label(RichText::new(format!("{size}{}", l.reason)).small().weak());
                    });
                });
            }
        });

    ui.separator();
    let n = checked.iter().filter(|c| **c).count();
    let bytes: u64 = items.iter().zip(checked.iter()).filter(|(_, c)| **c).map(|(l, _)| l.size).sum();
    let risky = items.iter().zip(checked.iter()).any(|(l, c)| *c && l.confidence != Confidence::High);
    ui.checkbox(permanent, "Delete files permanently instead of using the Recycle Bin");
    ui.weak(format!(
        "Registry entries, services, tasks and firewall rules are backed up to {} before removal.",
        std::env::var("LOCALAPPDATA").map(|l| format!(r"{l}\RustyDrive\Backups")).unwrap_or_default()
    ));
    if risky {
        ui.checkbox(confirmed, RichText::new("I've checked the \"likely\"/\"check\" items I ticked; they belong to this app").color(Color32::from_rgb(230, 180, 70)));
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let label = format!("Remove {n} items{}", if bytes > 0 { format!(" ({})", format_size(bytes)) } else { String::new() });
        if danger_button(ui, &label, n > 0 && (!risky || *confirmed)) {
            let chosen: Vec<Leftover> =
                items.iter().zip(checked.iter()).filter(|(_, c)| **c).map(|(l, _)| l.clone()).collect();
            let perm = *permanent;
            let label = title.trim_start_matches("Leftovers from ").to_string();
            let task = Task::spawn(ctx, move |status| leftovers::remove(chosen, &label, perm, status));
            *next = Some(Step::Cleaning { title: "Cleaning up".into(), task });
        }
        if ui.button("Cancel").clicked() {
            *close = true;
        }
    });
}

fn report_view(ui: &mut Ui, title: &str, report: &Report, reboot: &mut Option<String>, close: &mut bool) {
    let ok = report.outcomes.iter().filter(|o| o.result.is_ok()).count();
    let failed = report.outcomes.len() - ok;
    ui.heading(title);
    ui.label(if failed == 0 {
        format!("All {ok} items were removed.")
    } else {
        format!("{ok} items removed, {failed} could not be removed.")
    });
    ui.add_space(6.0);
    egui::ScrollArea::vertical().max_height(320.0).auto_shrink([false, true]).show(ui, |ui| {
        for o in &report.outcomes {
            ui.horizontal(|ui| {
                match &o.result {
                    Ok(()) => ui.colored_label(Color32::from_rgb(90, 190, 120), "✔"),
                    Err(_) => ui.colored_label(Color32::from_rgb(240, 110, 100), "✖"),
                };
                ui.vertical(|ui| {
                    ui.add(egui::Label::new(RichText::new(o.item.display()).monospace().size(12.0)).truncate());
                    if let Err(e) = &o.result {
                        ui.label(RichText::new(e).small().color(Color32::from_rgb(240, 160, 90)));
                    }
                });
            });
        }
    });
    ui.add_space(8.0);
    if !report.locked.is_empty() {
        ui.weak("Some files are locked by a running program. Close it and try again, or have Windows delete them on the next restart.");
        if reboot.is_none() && ui.button(format!("Delete {} locked items at next restart", report.locked.len())).clicked() {
            let mut n = 0;
            let mut errors = Vec::new();
            for p in &report.locked {
                match remove::delete_at_reboot(p) {
                    Ok(c) => n += c,
                    Err(e) => errors.push(e),
                }
            }
            *reboot = Some(if errors.is_empty() {
                format!("{n} items will be deleted when Windows restarts.")
            } else {
                format!("{n} items scheduled; {} failed: {}", errors.len(), errors[0])
            });
        }
        if let Some(msg) = reboot {
            ui.label(msg.as_str());
        }
    }
    ui.horizontal(|ui| {
        if ui.button("Open backup folder").clicked() {
            let _ = std::process::Command::new("explorer.exe").arg(&report.backup_dir).spawn();
        }
        if ui.button("Close").clicked() {
            *close = true;
        }
    });
}
