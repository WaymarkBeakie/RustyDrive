//! The "Cleanup suggestions" and "Duplicates" views shown in the main area.

use crate::removal_ui::BulkRequest;
use rustydrive::bulk::BulkItem;
use rustydrive::dupes::{self, DupResult, Group, Keep, Options};
use rustydrive::safety::Rules;
use rustydrive::suggest::{self, Risk, Suggestion};
use rustydrive::tree::{Metric, ROOT, Tree};
use rustydrive::{format_count, format_size};
use eframe::egui::{self, Color32, RichText, Ui};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;

const GREEN: Color32 = Color32::from_rgb(90, 190, 120);
const AMBER: Color32 = Color32::from_rgb(230, 180, 70);
const BLUE: Color32 = Color32::from_rgb(120, 160, 230);

pub enum Out {
    /// Select (and reveal) this node in the folder tree / details.
    Select(u32),
    Delete(BulkRequest),
}

fn danger_button(ui: &mut Ui, text: &str, enabled: bool) -> bool {
    let b = egui::Button::new(RichText::new(text).color(Color32::WHITE).strong()).fill(Color32::from_rgb(170, 50, 45));
    ui.add_enabled(enabled, b).clicked()
}

fn date(secs: u32) -> String {
    if secs == 0 {
        return "date unknown".into();
    }
    // Civil date from days since 1970 (UTC is fine for display at day precision).
    let z = secs as i64 / 86_400 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y}-{m:02}-{d:02}")
}

// ====================================================================== suggestions

#[derive(Default)]
pub struct SuggestView {
    /// (tree generation, metric) the list was built for.
    key: Option<(u64, Metric)>,
    list: Vec<Suggestion>,
    checked: Vec<Vec<bool>>,
}

impl SuggestView {
    pub fn show(&mut self, ui: &mut Ui, tree: &Tree, generation: u64, metric: Metric, rules: &Rules) -> Option<Out> {
        if self.key != Some((generation, metric)) {
            self.list = suggest::suggest(tree, metric, rules);
            self.checked = self.list.iter().map(|s| s.items.iter().map(|i| i.default_on).collect()).collect();
            self.key = Some((generation, metric));
        }
        let mut out = None;
        let now = suggest::now();

        let total_safe: u64 = self.list.iter().filter(|s| s.risk == Risk::Safe).map(|s| s.size()).sum();
        let total_review: u64 = self.list.iter().filter(|s| s.risk == Risk::Review).map(|s| s.size()).sum();
        ui.horizontal(|ui| {
            ui.heading("Cleanup suggestions");
            ui.add_space(10.0);
            ui.label(RichText::new(format!("{} safe to clean", format_size(total_safe))).color(GREEN));
            ui.weak("·");
            ui.label(RichText::new(format!("{} to review", format_size(total_review))).color(AMBER));
        });
        ui.weak("Found in this scan. Nothing is removed until you press the button at the bottom and confirm. Click a path to see it in the folder tree.");
        if self.list.is_empty() {
            ui.add_space(20.0);
            ui.label("No suggestions for this scan. Scan your system drive (usually C:) to find caches and temporary files.");
            return None;
        }
        ui.add_space(4.0);

        let footer = 44.0;
        egui::ScrollArea::vertical()
            .id_salt("suggestions")
            .max_height(ui.available_height() - footer)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (si, s) in self.list.iter().enumerate() {
                    let checked = &mut self.checked[si];
                    let on = checked.iter().filter(|c| **c).count();
                    let on_size: u64 = s.items.iter().zip(checked.iter()).filter(|(_, c)| **c).map(|(i, _)| i.size).sum();
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            if s.risk != Risk::Info {
                                let mut all = on == checked.len();
                                let mixed = on > 0 && !all;
                                if ui.add(egui::Checkbox::new(&mut all, "").indeterminate(mixed)).changed() {
                                    checked.iter_mut().for_each(|c| *c = all);
                                }
                            }
                            let (badge, col, tip) = match s.risk {
                                Risk::Safe => ("SAFE", GREEN, "Recreated automatically; nothing you made is lost"),
                                Risk::Review => ("REVIEW", AMBER, "Probably not needed, but look it over first"),
                                Risk::Info => ("INFO", BLUE, "Can't be deleted here; see the explanation"),
                            };
                            ui.label(RichText::new(badge).small().strong().color(col)).on_hover_text(tip);
                            ui.label(RichText::new(&s.title).strong().size(15.0));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(RichText::new(format_size(s.size())).strong().size(15.0));
                                if s.risk != Risk::Info {
                                    ui.weak(format!("{} of {} items ticked ({})  ", on, s.items.len(), format_size(on_size)));
                                }
                            });
                        });
                        ui.add(egui::Label::new(RichText::new(&s.why).small()).wrap());
                        if s.risk == Risk::Info || s.items.is_empty() {
                            return;
                        }
                        egui::CollapsingHeader::new(RichText::new("Show items").small())
                            .id_salt(("sugg", si))
                            .show(ui, |ui| {
                                const MAX_ROWS: usize = 400;
                                for (ii, item) in s.items.iter().enumerate().take(MAX_ROWS) {
                                    ui.horizontal(|ui| {
                                        ui.checkbox(&mut checked[ii], "");
                                        ui.label(RichText::new(format!("{:>9}", format_size(item.size))).monospace().size(12.0));
                                        let r = ui
                                            .add(egui::Button::new(RichText::new(item.path.display().to_string()).monospace().size(12.0)).frame(false).truncate())
                                            .on_hover_text(format!("{}\n{}", item.path.display(), suggest::age_text(item.modified, now)));
                                        if r.clicked() {
                                            out = Some(Out::Select(item.node));
                                        }
                                        if !item.note.is_empty() {
                                            ui.label(RichText::new(&item.note).small().weak());
                                        }
                                    });
                                }
                                if s.items.len() > MAX_ROWS {
                                    ui.weak(format!("… and {} more (the box at the top ticks or unticks all of them)", s.items.len() - MAX_ROWS));
                                }
                            });
                    });
                    ui.add_space(4.0);
                }
            });

        ui.separator();
        let (n, bytes) = self.list.iter().zip(self.checked.iter()).fold((0usize, 0u64), |acc, (s, c)| {
            s.items.iter().zip(c.iter()).filter(|(_, c)| **c).fold(acc, |(n, b), (i, _)| (n + 1, b + i.size))
        });
        ui.horizontal(|ui| {
            if danger_button(ui, &format!("Clean up {} items ({})…", format_count(n as u64), format_size(bytes)), n > 0) {
                let items: Vec<BulkItem> = self
                    .list
                    .iter()
                    .zip(self.checked.iter())
                    .flat_map(|(s, c)| s.items.iter().zip(c.iter()).filter(|(_, c)| **c).map(|(i, _)| i))
                    .map(|i| BulkItem { path: i.path.clone(), size: i.size, keep: None })
                    .collect();
                out = Some(Out::Delete(BulkRequest {
                    title: "Clean up the selected items?".into(),
                    items,
                    note: "Close browsers and other apps first; files that are in use are skipped.".into(),
                }));
            }
            if ui.button("Tick defaults").on_hover_text("Tick safe items, untick everything to review").clicked() {
                for (s, c) in self.list.iter().zip(self.checked.iter_mut()) {
                    for (i, c) in s.items.iter().zip(c.iter_mut()) {
                        *c = i.default_on;
                    }
                }
            }
            if ui.button("Untick all").clicked() {
                self.checked.iter_mut().flatten().for_each(|c| *c = false);
            }
        });
        out
    }
}

// ====================================================================== duplicates

struct Job {
    progress: Arc<dupes::Progress>,
    handle: Option<JoinHandle<Result<DupResult, String>>>,
    generation: u64,
}

const PAGE: usize = 100;

pub struct DupesView {
    min_size: u64,
    folders: bool,
    only_view_root: bool,
    job: Option<Job>,
    result: Option<(u64, DupResult)>,
    /// Per group, per member: marked for deletion.
    marked: Vec<Vec<bool>>,
    keep: Keep,
    filter: String,
    error: Option<String>,
    review: bool,
    show_untouched: bool,
    shown: usize,
}

impl Default for DupesView {
    fn default() -> Self {
        DupesView {
            min_size: 1024 * 1024,
            folders: true,
            only_view_root: false,
            job: None,
            result: None,
            marked: Vec::new(),
            keep: Keep::Smart,
            filter: String::new(),
            error: None,
            review: false,
            show_untouched: false,
            shown: PAGE,
        }
    }
}

fn keep_label(k: Keep) -> &'static str {
    match k {
        Keep::Smart => "the best guess (recommended)",
        Keep::Oldest => "the oldest copy",
        Keep::Newest => "the newest copy",
        Keep::ShortestPath => "the copy with the shortest path",
        Keep::LongestPath => "the copy with the longest path",
    }
}

fn group_name(g: &Group) -> String {
    g.members[0].path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

impl DupesView {
    pub fn is_running(&self) -> bool {
        self.job.is_some()
    }

    /// After files were deleted: drop members that no longer exist.
    pub fn prune(&mut self) {
        let Some((_, res)) = &mut self.result else { return };
        let mut groups = Vec::new();
        let mut marks = Vec::new();
        for (g, m) in std::mem::take(&mut res.groups).into_iter().zip(std::mem::take(&mut self.marked)) {
            let (members, m): (Vec<_>, Vec<_>) = g.members.into_iter().zip(m).filter(|(x, _)| x.path.exists()).unzip();
            if members.len() > 1 {
                groups.push(Group { members, ..g });
                marks.push(m);
            }
        }
        res.groups = groups;
        self.marked = marks;
    }

    fn start(&mut self, ctx: &egui::Context, tree: &Tree, generation: u64, view_root: u32) {
        let progress = Arc::new(dupes::Progress::default());
        let p = progress.clone();
        let tree = tree.clone();
        let scope = if self.only_view_root { view_root } else { ROOT };
        let opt = Options { min_size: self.min_size, folders: self.folders };
        let ctx = ctx.clone();
        let handle = std::thread::spawn(move || {
            let r = dupes::find(&tree, scope, &opt, &p);
            ctx.request_repaint();
            r
        });
        self.error = None;
        self.result = None;
        self.review = false;
        self.shown = PAGE;
        self.job = Some(Job { progress, handle: Some(handle), generation });
    }

    fn auto_mark(&mut self) {
        let Some((_, res)) = &self.result else { return };
        for (g, m) in res.groups.iter().zip(self.marked.iter_mut()) {
            if self.keep == Keep::Smart && !dupes::auto_safe(g) {
                m.iter_mut().for_each(|x| *x = false);
                continue;
            }
            let k = dupes::keeper(g, self.keep);
            for (i, x) in m.iter_mut().enumerate() {
                // Copies used by programs or projects are only ever marked by hand.
                *x = i != k && g.members[i].protected.is_none();
            }
        }
        // Files inside a folder that is already going: don't count them twice, and never
        // keep the only copy in there.
        let doomed: Vec<String> = res
            .groups
            .iter()
            .zip(self.marked.iter())
            .filter(|(g, _)| g.is_folder)
            .flat_map(|(g, m)| g.members.iter().zip(m.iter()).filter(|(_, x)| **x).map(|(mem, _)| format!("{}\\", rustydrive::safety::norm(&mem.path))))
            .collect();
        if doomed.is_empty() {
            return;
        }
        let inside = |p: &std::path::Path| {
            let p = rustydrive::safety::norm(p);
            doomed.iter().any(|d| p.starts_with(d.as_str()))
        };
        for (g, m) in res.groups.iter().zip(self.marked.iter_mut()) {
            let gone: Vec<bool> = g.members.iter().map(|mem| inside(&mem.path)).collect();
            if !gone.iter().any(|x| *x) {
                continue;
            }
            for (x, gone) in m.iter_mut().zip(&gone) {
                if *gone {
                    *x = false;
                }
            }
            let survivors: Vec<usize> = (0..m.len()).filter(|&i| !gone[i]).collect();
            if !survivors.is_empty() && survivors.iter().all(|&i| m[i]) {
                let best = *survivors.iter().max_by_key(|&&i| dupes::keep_score(&g.members[i])).unwrap();
                m[best] = false;
            }
        }
    }

    fn options(&mut self, ui: &mut Ui, tree: &Tree, view_root: u32) {
        egui::CollapsingHeader::new("Options").id_salt("dupe_opts").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("Ignore files smaller than");
                egui::ComboBox::from_id_salt("dupe_min").selected_text(format_size(self.min_size)).show_ui(ui, |ui| {
                    for s in [0u64, 100 * 1024, 1024 * 1024, 10 * 1024 * 1024, 100 * 1024 * 1024, 1024 * 1024 * 1024] {
                        let label = if s == 0 { "nothing (all files)".to_string() } else { format_size(s) };
                        ui.selectable_value(&mut self.min_size, s, label);
                    }
                });
            });
            ui.checkbox(&mut self.folders, "Also find whole folders that are duplicates");
            let here = tree.name(view_root).to_string();
            ui.add_enabled_ui(view_root != ROOT, |ui| {
                ui.checkbox(&mut self.only_view_root, format!("Only look inside \"{here}\" (the folder shown in the treemap)"));
            });
        });
    }

    pub fn show(&mut self, ui: &mut Ui, tree: &Tree, generation: u64, view_root: u32) -> Option<Out> {
        let mut out = None;
        if let Some(job) = &mut self.job {
            if job.handle.as_ref().is_some_and(|h| h.is_finished()) {
                let gen_ = job.generation;
                match job.handle.take().unwrap().join() {
                    Ok(Ok(res)) => {
                        self.marked = res.groups.iter().map(|g| vec![false; g.members.len()]).collect();
                        self.result = Some((gen_, res));
                        self.auto_mark();
                    }
                    Ok(Err(e)) => self.error = Some(e),
                    Err(_) => self.error = Some("The duplicate search crashed unexpectedly.".into()),
                }
                self.job = None;
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            }
        }

        ui.heading("Duplicate files");

        if let Some(job) = &self.job {
            let p = &job.progress;
            let (db, tb) = (p.done_bytes.load(Ordering::Relaxed), p.total_bytes.load(Ordering::Relaxed));
            let (df, tf) = (p.done_files.load(Ordering::Relaxed), p.total_files.load(Ordering::Relaxed));
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("Looking for identical files…").size(16.0));
                ui.weak(p.phase());
                ui.add_space(6.0);
                let frac = if tb > 0 { db as f32 / tb as f32 } else if tf > 0 { df as f32 / tf as f32 } else { 0.0 };
                ui.add(egui::ProgressBar::new(frac).show_percentage().desired_width(420.0));
                if tb > 0 {
                    ui.weak(format!("{} of {} checked", format_size(db), format_size(tb)));
                }
                ui.add_space(8.0);
                if ui.button("Cancel").clicked() {
                    p.cancel.store(true, Ordering::Relaxed);
                }
            });
            return None;
        }

        if let Some(e) = &self.error {
            ui.colored_label(Color32::from_rgb(240, 110, 100), e);
        }

        let Some((res_gen, res)) = &self.result else {
            ui.add_space(12.0);
            ui.label(RichText::new("Find files that are stored more than once, even under different names.").size(15.0));
            ui.label("RustyDrive compares what's inside the files, not just their names, so only true copies are found. It then picks the best copy of each to keep and offers to remove the rest.");
            ui.add_space(12.0);
            if big_button(ui, "🔍  Find duplicates", Color32::from_rgb(45, 110, 190)) {
                self.start(ui.ctx(), tree, generation, view_root);
            }
            ui.add_space(10.0);
            self.options(ui, tree, view_root);
            return None;
        };
        let stale = *res_gen != generation;

        // Current plan, from the marks.
        let (mut copies, mut bytes, mut groups_marked, mut untouched, mut untouched_bytes) = (0u64, 0u64, 0u64, 0u64, 0u64);
        for (g, m) in res.groups.iter().zip(self.marked.iter()) {
            let n = m.iter().filter(|x| **x).count() as u64;
            copies += n;
            bytes += n * g.size;
            groups_marked += (n > 0) as u64;
            let left = (g.members.len() as u64 - 1).saturating_sub(n);
            untouched += left;
            untouched_bytes += left * g.size;
        }

        ui.add_space(6.0);
        egui::Frame::group(ui.style()).fill(Color32::from_rgb(30, 42, 36)).inner_margin(14.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if res.groups.is_empty() {
                ui.label(RichText::new("✔  No duplicate files found.").size(18.0).color(GREEN));
                return;
            }
            if copies == 0 {
                ui.label(RichText::new("Nothing to remove automatically").size(18.0));
                ui.label(format!(
                    "{} duplicate copies ({}) were found, but they belong to programs or projects, or are kept together on purpose, so removing them could break something.",
                    format_count(untouched),
                    format_size(untouched_bytes)
                ));
                ui.add_space(8.0);
                let label = if self.review { "Hide the list".to_string() } else { format!("Show the {} copies and pick by hand", format_count(untouched)) };
                if ui.button(RichText::new(label).size(14.0)).clicked() {
                    self.review = !self.review;
                    // Nothing is auto-picked, so a list of only picked items would be empty.
                    self.show_untouched = true;
                }
            } else {
                ui.label(RichText::new(format!("You can free up {}", format_size(bytes))).size(22.0).strong().color(GREEN));
                ui.label(format!(
                    "{} extra copies of {} files. RustyDrive keeps the best copy of each one (the original name, not the one in Downloads, Temp or a backup folder) and moves the extra copies to the Recycle Bin, so you can still get them back.",
                    format_count(copies),
                    format_count(groups_marked)
                ));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if big_button(ui, &format!("🗑  Remove {} extra copies ({})", format_count(copies), format_size(bytes)), Color32::from_rgb(170, 50, 45)) {
                        let mut items: Vec<BulkItem> = Vec::new();
                        for (g, m) in res.groups.iter().zip(self.marked.iter()) {
                            let Some(keep) = g.members.iter().zip(m.iter()).find(|(_, x)| !**x).map(|(k, _)| k.path.clone()) else { continue };
                            for (mem, x) in g.members.iter().zip(m.iter()) {
                                if *x {
                                    items.push(BulkItem { path: mem.path.clone(), size: g.size, keep: Some(keep.clone()) });
                                }
                            }
                        }
                        out = Some(Out::Delete(BulkRequest {
                            title: "Remove the extra copies?".into(),
                            items,
                            note: "One copy of every file is kept. Each extra copy is checked byte-for-byte against the kept copy right before it is removed.".into(),
                        }));
                    }
                    ui.add_space(8.0);
                    let label = if self.review { "Hide the list" } else { "Show me what will be removed" };
                    if ui.button(RichText::new(label).size(14.0)).clicked() {
                        self.review = !self.review;
                    }
                });
            }
            if untouched > 0 && copies > 0 {
                ui.add_space(6.0);
                ui.weak(format!(
                    "Left alone: {} copies ({}) that belong to programs or projects, or are kept together on purpose inside one folder. You can still pick them by hand in the list.",
                    format_count(untouched),
                    format_size(untouched_bytes)
                ));
            }
        });
        if stale {
            ui.colored_label(AMBER, "Files have changed since this search. Everything is re-checked before removal, but searching again gives an up-to-date list.");
        }
        let stats = format!(
            "Checked {} files ({}) in {:.0}s{}",
            format_count(res.hashed_files),
            format_size(res.hashed_bytes),
            res.elapsed.as_secs_f32(),
            if res.skipped > 0 { format!(" · {} files couldn't be read", format_count(res.skipped)) } else { String::new() }
        );
        let empty = res.groups.is_empty();
        let mut again = false;
        ui.horizontal(|ui| {
            again = ui.small_button("🔍 Search again").clicked();
            ui.weak(stats);
        });
        if again {
            self.start(ui.ctx(), tree, generation, view_root);
            return out;
        }
        self.options(ui, tree, view_root);

        if !self.review || empty {
            return out;
        }

        // ------------------------------------------------------------------ review list
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("Keep");
            let before = self.keep;
            egui::ComboBox::from_id_salt("dupe_keep").selected_text(keep_label(self.keep)).show_ui(ui, |ui| {
                for k in [Keep::Smart, Keep::Oldest, Keep::Newest, Keep::ShortestPath, Keep::LongestPath] {
                    ui.selectable_value(&mut self.keep, k, keep_label(k));
                }
            });
            if self.keep != before {
                self.auto_mark();
            }
            ui.add_space(10.0);
            ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("🔎 Search by name or folder").desired_width(220.0));
            ui.checkbox(&mut self.show_untouched, "Show files that are left alone");
        });

        let Some((_, res)) = &self.result else { return out };
        let filter = self.filter.to_lowercase();
        let visible: Vec<usize> = (0..res.groups.len())
            .filter(|&gi| self.show_untouched || self.marked[gi].iter().any(|x| *x))
            .filter(|&gi| filter.is_empty() || res.groups[gi].members.iter().any(|m| m.path.to_string_lossy().to_lowercase().contains(&filter)))
            .collect();
        let marked = &mut self.marked;
        let mut more = false;
        egui::ScrollArea::vertical().id_salt("dupes").auto_shrink([false, false]).show(ui, |ui| {
            for &gi in visible.iter().take(self.shown) {
                let g = &res.groups[gi];
                let m = &mut marked[gi];
                let n = m.iter().filter(|x| **x).count();
                let icon = if g.is_folder { "📁" } else { "📄" };
                let head = if n > 0 {
                    format!("{icon} {}   ·   {} to remove   ·   {}", group_name(g), n, format_size(n as u64 * g.size))
                } else {
                    format!("{icon} {}   ·   {} copies, left alone   ·   {} each", group_name(g), g.members.len(), format_size(g.size))
                };
                egui::CollapsingHeader::new(head).id_salt(("dupe_group", gi)).show(ui, |ui| {
                    if n == 0 {
                        let why = g.members.iter().find_map(|mem| mem.protected).map(|w| format!("a copy is {w}")).unwrap_or_else(|| "the copies are kept together on purpose in one folder".into());
                        ui.label(RichText::new(format!("Left alone because {why}. Tick a copy to remove it anyway.")).small().weak());
                    } else if let Some(k) = m.iter().position(|x| !*x) {
                        ui.label(RichText::new(format!("Keeping this copy because {}:", dupes::keep_reason(g, k))).small().weak());
                    }
                    let unmarked = m.iter().filter(|x| !**x).count();
                    for (mi, mem) in g.members.iter().enumerate() {
                        ui.horizontal(|ui| {
                            let last_kept = !m[mi] && unmarked == 1;
                            ui.add_enabled_ui(!last_kept, |ui| {
                                ui.checkbox(&mut m[mi], "").on_hover_text("Remove this copy").on_disabled_hover_text("One copy is always kept");
                            });
                            let (tag, col) = if m[mi] { ("remove", Color32::from_rgb(230, 110, 90)) } else { ("keep", GREEN) };
                            ui.label(RichText::new(format!("{tag:<6}")).monospace().small().color(col));
                            ui.label(RichText::new(date(mem.modified)).monospace().small().weak());
                            if let Some(why) = mem.protected {
                                ui.label(RichText::new("⚠").color(AMBER))
                                    .on_hover_text(format!("This copy is {why}. Removing it can break that program or project."));
                            }
                            let r = ui
                                .add(egui::Button::new(RichText::new(mem.path.display().to_string()).monospace().size(12.0)).frame(false).truncate())
                                .on_hover_text(mem.path.display().to_string());
                            if r.clicked() {
                                out = Some(Out::Select(mem.node));
                            }
                        });
                    }
                });
            }
            if visible.len() > self.shown {
                ui.add_space(4.0);
                more = ui.button(format!("Show more ({} not shown)", visible.len() - self.shown)).clicked();
            }
            if visible.is_empty() {
                ui.weak("Nothing matches.");
            }
        });
        if more {
            self.shown += PAGE;
        }
        out
    }
}

fn big_button(ui: &mut Ui, text: &str, fill: Color32) -> bool {
    let b = egui::Button::new(RichText::new(text).size(16.0).strong().color(Color32::WHITE)).fill(fill).min_size(egui::vec2(0.0, 36.0));
    ui.add(b).clicked()
}
