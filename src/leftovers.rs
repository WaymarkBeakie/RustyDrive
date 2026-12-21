//! Finds and removes what an uninstalled app leaves behind.

use crate::apps::InstalledApp;
use crate::remove::{self, DeleteStats, Hive};
use crate::safety::{self, KnownDirs, Rules, norm};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use winreg::RegKey;
use winreg::enums::KEY_READ;

/// What to look for.
#[derive(Clone, Debug)]
pub struct Target {
    pub name: String,
    pub publisher: String,
    pub install_dir: Option<PathBuf>,
    pub uninstall_key: Option<(Hive, String)>,
    /// A registered but untrusted location (shared/publisher folder): offered unticked.
    pub registered_dir: Option<PathBuf>,
    /// Other installed apps that live inside the install folder.
    pub contains_apps: Vec<String>,
}

impl Target {
    /// `all` is the full app list, used to spot other apps inside this one's folder.
    pub fn from_app(a: &InstalledApp, all: &[InstalledApp]) -> Target {
        let contains_apps = a
            .install_dir
            .as_ref()
            .map(|d| crate::apps::apps_inside(all, d).into_iter().map(|o| o.name.clone()).collect())
            .unwrap_or_default();
        Target {
            name: a.name.clone(),
            publisher: a.publisher.clone(),
            install_dir: a.install_dir.clone(),
            uninstall_key: Some((a.hive, a.key.clone())),
            // Never offer a registered folder that holds, or is, another app's folder
            // (e.g. games that register the whole Steam folder).
            registered_dir: a.registered_dir.clone().filter(|d| {
                let nd = norm(d);
                !all.iter().any(|o| {
                    !(o.name == a.name && o.key == a.key)
                        && [&o.install_dir, &o.registered_dir]
                            .into_iter()
                            .flatten()
                            .any(|od| safety::is_same_or_inside(&norm(od), &nd))
                })
            }),
            contains_apps,
        }
    }

    /// For a folder deleted by hand: look for data named like it.
    pub fn from_folder(path: &Path) -> Target {
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let publisher = path
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        Target {
            name,
            publisher,
            install_dir: Some(path.to_path_buf()),
            uninstall_key: None,
            registered_dir: None,
            contains_apps: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Item {
    Path(PathBuf),
    RegKey { hive: Hive, path: String },
    RegValue { hive: Hive, key: String, name: String },
    Service(String),
    Task(String),
    FirewallRule { id: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Confidence {
    Low,
    Medium,
    High,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Category {
    InstallFolder,
    AppData,
    Shortcut,
    Registry,
    Autostart,
    Service,
    Task,
    Firewall,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Category::InstallFolder => "Program files",
            Category::AppData => "App data and settings",
            Category::Shortcut => "Shortcuts",
            Category::Registry => "Registry entries",
            Category::Autostart => "Startup entries",
            Category::Service => "Windows services",
            Category::Task => "Scheduled tasks",
            Category::Firewall => "Firewall rules",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Leftover {
    pub item: Item,
    pub category: Category,
    pub confidence: Confidence,
    /// Why it matched, shown to the user.
    pub reason: String,
    /// Bytes on disk, for files and folders.
    pub size: u64,
}

impl Leftover {
    pub fn display(&self) -> String {
        match &self.item {
            Item::Path(p) => p.display().to_string(),
            Item::RegKey { hive, path } => format!(r"{}\{}", hive.short(), path),
            Item::RegValue { hive, key, name } => format!(r"{}\{}  →  {}", hive.short(), key, name),
            Item::Service(n) => format!("Service: {n}"),
            Item::Task(n) => format!("Task: {n}"),
            Item::FirewallRule { id } => format!("Firewall rule {id}"),
        }
    }
}

// ---------------------------------------------------------------- name matching

/// Lowercase letters and digits only ('+' kept as 'p', so "Notepad++" is not "Notepad").
pub fn squash(s: &str) -> String {
    s.chars()
        .filter_map(|c| if c == '+' { Some('p') } else { c.is_alphanumeric().then_some(c) })
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Names that are far too generic to match on.
const GENERIC: &[&str] = &[
    "microsoft", "windows", "common", "commonfiles", "shared", "update", "updater", "temp", "tmp", "cache",
    "data", "program", "programs", "files", "system", "app", "apps", "application", "games", "game",
    "software", "tools", "tool", "inc", "corporation", "corp", "llc", "ltd", "gmbh", "packages", "package",
    "plugins", "config", "settings", "logs", "users", "user", "default", "public", "nvidia",
    "intel", "amd", "google", "mozilla", "adobe", "launcher", "setup", "installer", "runtime", "redist",
    "x64", "x86", "bin", "lib", "local", "roaming", "documents", "steamapps", "common",
];

pub struct Matcher {
    names: Vec<String>,
    publishers: Vec<String>,
}

impl Matcher {
    pub fn new(t: &Target) -> Matcher {
        let mut names = Vec::new();
        let add = |v: &mut Vec<String>, s: &str| {
            let q = squash(s);
            if q.len() >= 4 && !GENERIC.contains(&q.as_str()) && !v.contains(&q) {
                v.push(q);
            }
        };
        add(&mut names, &t.name);
        // "7-Zip 23.01 (x64 edition)" -> "7-Zip"
        let base = strip_version(&t.name);
        add(&mut names, &base);
        if !t.publisher.is_empty() {
            // "Valve Corporation  Half-Life" style names without the publisher prefix.
            let lower = base.to_lowercase();
            let first_pub_word = t.publisher.split_whitespace().next().unwrap_or("").to_lowercase();
            if !first_pub_word.is_empty() && lower.starts_with(&first_pub_word) {
                add(&mut names, base[first_pub_word.len()..].trim());
            }
        }
        if let Some(d) = &t.install_dir
            && let Some(n) = d.file_name() {
                add(&mut names, &n.to_string_lossy());
            }
        let mut publishers = Vec::new();
        let p = strip_company_suffix(&t.publisher);
        add(&mut publishers, &p);
        add(&mut publishers, &t.publisher);
        publishers.retain(|p| !names.contains(p));
        Matcher { names, publishers }
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// How well a folder/key/shortcut name matches the app.
    pub fn name_match(&self, candidate: &str) -> Option<Confidence> {
        let c = squash(candidate);
        if c.len() < 4 || GENERIC.contains(&c.as_str()) {
            return None;
        }
        let mut best = None;
        for n in &self.names {
            if c == *n {
                return Some(Confidence::High);
            }
            let (short, long) = if c.len() < n.len() { (&c, n) } else { (n, &c) };
            if short.len() >= 5 && long.starts_with(short.as_str()) && short.len() * 10 >= long.len() * 6 {
                best = Some(Confidence::Medium);
            }
        }
        best
    }

    pub fn publisher_match(&self, candidate: &str) -> bool {
        let c = squash(candidate);
        self.publishers.contains(&c)
    }
}

fn strip_version(name: &str) -> String {
    let mut s = name.to_string();
    for (open, close) in [('(', ')'), ('[', ']')] {
        while let (Some(a), Some(b)) = (s.find(open), s.find(close)) {
            if b > a {
                s.replace_range(a..=b, " ");
            } else {
                break;
            }
        }
    }
    let words: Vec<&str> = s
        .split_whitespace()
        .filter(|w| {
            let lw = w.to_lowercase();
            let versionish = w.trim_start_matches(['v', 'V']).chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-')
                && w.chars().any(|c| c.is_ascii_digit());
            !versionish && !matches!(lw.as_str(), "x64" | "x86" | "64-bit" | "32-bit" | "(x64)" | "-")
        })
        .collect();
    words.join(" ")
}

fn strip_company_suffix(p: &str) -> String {
    let mut words: Vec<&str> = p.split_whitespace().collect();
    while let Some(last) = words.last() {
        let l = last.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
        if matches!(l.as_str(), "inc" | "corporation" | "corp" | "llc" | "ltd" | "limited" | "gmbh" | "co" | "s.a" | "sa" | "ag" | "bv" | "srl" | "oy" | "ab" | "pty" | "software" | "games" | "studios" | "entertainment" | "interactive") {
            words.pop();
        } else {
            break;
        }
    }
    words.join(" ")
}

// ---------------------------------------------------------------- finding

struct Finder<'a> {
    rules: &'a Rules,
    matcher: Matcher,
    /// Normalised install folder, when it is specific enough to match paths against.
    dir: Option<String>,
    out: Vec<Leftover>,
    seen: HashSet<Item>,
}

/// Searches the machine for traces of `t`. Read-only; takes a few seconds.
pub fn find(t: &Target, progress: &dyn Fn(&str)) -> Vec<Leftover> {
    let rules = Rules::new();
    let dir = t
        .install_dir
        .as_ref()
        .filter(|d| rules.check(d).is_ok() && d.components().count() >= 3)
        .map(|d| norm(d));
    let mut f = Finder { rules: &rules, matcher: Matcher::new(t), dir, out: Vec::new(), seen: HashSet::new() };
    let k = KnownDirs::get();

    progress("Looking for program and data folders");
    if let Some(d) = &t.install_dir
        && d.exists() && rules.check(d).is_ok() {
            if t.contains_apps.is_empty() {
                f.push_path(d.clone(), Category::InstallFolder, Confidence::High, "install folder".into());
            } else {
                let others = t.contains_apps.join(", ");
                f.push_path(d.clone(), Category::InstallFolder, Confidence::Medium, format!("install folder, but it also contains: {others}"));
            }
        }
    if let Some(d) = &t.registered_dir
        && d.exists() && rules.check(d).is_ok() {
            f.push_path(d.clone(), Category::InstallFolder, Confidence::Low, "registered install location, but it is shared with other apps or is a publisher folder".into());
        }
    for root in k.program_files.iter().chain(k.local_programs.iter()) {
        f.scan_dir(root, Category::InstallFolder, true);
    }
    for lib in steam_libraries() {
        f.scan_dir(&lib, Category::InstallFolder, false);
    }
    for root in &k.common_files {
        f.scan_dir(root, Category::InstallFolder, true);
    }
    for root in [&k.roaming, &k.local, &k.local_low, &k.program_data, &k.temp, &k.saved_games].into_iter().flatten() {
        f.scan_dir(root, Category::AppData, true);
    }
    if let Some(docs) = &k.documents {
        f.scan_dir(docs, Category::AppData, false);
        f.scan_dir(&docs.join("My Games"), Category::AppData, false);
    }

    progress("Looking for shortcuts");
    for sm in &k.start_menus {
        f.scan_shortcuts(sm, 2);
    }
    for d in &k.desktops {
        f.scan_shortcuts(d, 0);
    }

    progress("Searching the registry");
    if let Some((hive, key)) = &t.uninstall_key
        && remove::key_exists(*hive, key) {
            f.push(Leftover {
                item: Item::RegKey { hive: *hive, path: key.clone() },
                category: Category::Registry,
                confidence: Confidence::High,
                reason: "uninstall entry still listed in Installed apps".into(),
                size: 0,
            });
        }
    f.scan_software_keys();
    f.scan_autostart();
    f.scan_app_paths();

    if f.dir.is_some() {
        progress("Searching file associations and COM registrations");
        f.scan_classes();
    }
    progress("Checking services");
    f.scan_services();
    progress("Checking scheduled tasks");
    if let Some(win) = std::env::var_os("WINDIR") {
        let tasks = PathBuf::from(win).join(r"System32\Tasks");
        f.scan_tasks(&tasks, &tasks);
    }
    progress("Checking firewall rules");
    f.scan_firewall();

    progress("Measuring folders");
    for l in &mut f.out {
        if let Item::Path(p) = &l.item {
            l.size = disk_size(p);
        }
    }
    f.out.sort_by(|a, b| a.category.cmp(&b.category).then(b.confidence.cmp(&a.confidence)).then(b.size.cmp(&a.size)));
    f.out
}

impl Finder<'_> {
    fn push(&mut self, l: Leftover) {
        if self.seen.insert(l.item.clone()) {
            self.out.push(l);
        }
    }

    fn push_path(&mut self, p: PathBuf, cat: Category, conf: Confidence, reason: String) {
        if self.rules.check(&p).is_err() {
            return;
        }
        // Skip anything already covered by a folder we are removing.
        let np = norm(&p);
        let covered = self.out.iter().any(|l| matches!(&l.item, Item::Path(q) if safety::is_inside(&np, &norm(q))));
        if covered {
            return;
        }
        self.push(Leftover { item: Item::Path(p), category: cat, confidence: conf, reason, size: 0 });
    }

    /// Text such as a command line points into the install folder.
    fn refers_to_dir(&self, text: &str) -> bool {
        let Some(dir) = &self.dir else { return false };
        let t = expand_env(text).to_lowercase().replace('/', "\\");
        let t = t.replace(r"\??\", "");
        match t.find(dir.as_str()) {
            Some(i) => {
                let after = t.as_bytes().get(i + dir.len()).copied();
                matches!(after, None | Some(b'\\') | Some(b'"') | Some(b' ') | Some(b'|') | Some(b',') | Some(0))
            }
            None => false,
        }
    }

    /// Children of `root` named like the app, and (with `publisher_level`) children of a
    /// publisher-named folder.
    fn scan_dir(&mut self, root: &Path, cat: Category, publisher_level: bool) {
        let Ok(rd) = fs::read_dir(root) else { return };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let path = e.path();
            let is_dir = e.file_type().map(|t| t.is_dir() && !t.is_symlink()).unwrap_or(false);
            if let Some(conf) = self.matcher.name_match(&name) {
                let what = if is_dir { "folder" } else { "file" };
                self.push_path(path, cat, conf, format!("{what} named like the app"));
            } else if is_dir && publisher_level && self.matcher.publisher_match(&name) {
                self.scan_publisher_dir(&path, cat);
            }
        }
    }

    fn scan_publisher_dir(&mut self, dir: &Path, cat: Category) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        let mut total = 0;
        let mut matched = 0;
        for e in rd.flatten() {
            total += 1;
            let name = e.file_name().to_string_lossy().to_string();
            if let Some(conf) = self.matcher.name_match(&name) {
                matched += 1;
                self.push_path(e.path(), cat, conf, "inside the publisher's folder".into());
            }
        }
        if total == 0 || (matched > 0 && matched == total) {
            self.push_path(
                dir.to_path_buf(),
                cat,
                Confidence::Low,
                "publisher folder that will be empty without this app".into(),
            );
        }
    }

    fn scan_shortcuts(&mut self, dir: &Path, depth: u32) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let path = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                if let Some(conf) = self.matcher.name_match(&name) {
                    self.push_path(path, Category::Shortcut, conf, "Start menu folder named like the app".into());
                } else if depth > 0 {
                    self.scan_shortcuts(&path, depth - 1);
                }
                continue;
            }
            let ext = path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
            if !matches!(ext.as_str(), "lnk" | "url") {
                continue;
            }
            let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            if self.dir.is_some() && file_mentions(&path, self.dir.as_deref().unwrap()) {
                self.push_path(path, Category::Shortcut, Confidence::High, "shortcut points into the install folder".into());
            } else if let Some(conf) = self.matcher.name_match(&stem) {
                self.push_path(path, Category::Shortcut, conf.min(Confidence::Medium), "shortcut named like the app".into());
            }
        }
    }

    fn scan_software_keys(&mut self) {
        const SKIP: &[&str] = &["microsoft", "classes", "policies", "wow6432node", "clients", "registeredapplications", "odbc"];
        for (hive, base) in [
            (Hive::CurrentUser, "Software"),
            (Hive::LocalMachine, "SOFTWARE"),
            (Hive::LocalMachine, r"SOFTWARE\WOW6432Node"),
        ] {
            let Ok(root) = hive.key().open_subkey_with_flags(base, KEY_READ) else { continue };
            for name in root.enum_keys().flatten() {
                if SKIP.contains(&name.to_lowercase().as_str()) {
                    continue;
                }
                let path = format!(r"{base}\{name}");
                if let Some(conf) = self.matcher.name_match(&name) {
                    self.push_reg(hive, path, conf, "settings key named like the app");
                } else if self.matcher.publisher_match(&name) {
                    let Ok(pk) = root.open_subkey_with_flags(&name, KEY_READ) else { continue };
                    let subs: Vec<String> = pk.enum_keys().flatten().collect();
                    let mut matched = 0;
                    for s in &subs {
                        if let Some(conf) = self.matcher.name_match(s) {
                            matched += 1;
                            self.push_reg(hive, format!(r"{path}\{s}"), conf, "settings key under the publisher's key");
                        }
                    }
                    if subs.is_empty() || (matched > 0 && matched == subs.len()) {
                        self.push_reg(hive, path, Confidence::Low, "publisher key that will be empty without this app");
                    }
                }
            }
        }
    }

    fn push_reg(&mut self, hive: Hive, path: String, conf: Confidence, reason: &str) {
        let covered = self.out.iter().any(|l| {
            matches!(&l.item, Item::RegKey { hive: h, path: p } if *h == hive && path.to_lowercase().starts_with(&(p.to_lowercase() + "\\")))
        });
        if !covered {
            self.push(Leftover {
                item: Item::RegKey { hive, path },
                category: Category::Registry,
                confidence: conf,
                reason: reason.into(),
                size: 0,
            });
        }
    }

    fn scan_autostart(&mut self) {
        for (hive, key) in [
            (Hive::CurrentUser, r"Software\Microsoft\Windows\CurrentVersion\Run"),
            (Hive::CurrentUser, r"Software\Microsoft\Windows\CurrentVersion\RunOnce"),
            (Hive::LocalMachine, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run"),
            (Hive::LocalMachine, r"SOFTWARE\Microsoft\Windows\CurrentVersion\RunOnce"),
            (Hive::LocalMachine, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run"),
            (Hive::LocalMachine, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\RunOnce"),
        ] {
            let Ok(k) = hive.key().open_subkey_with_flags(key, KEY_READ) else { continue };
            for (name, _) in k.enum_values().flatten() {
                let data: String = k.get_value(&name).unwrap_or_default();
                let conf = if self.refers_to_dir(&data) {
                    Some((Confidence::High, "starts a program from the install folder"))
                } else {
                    self.matcher.name_match(&name).map(|c| (c.min(Confidence::Medium), "startup entry named like the app"))
                };
                if let Some((conf, reason)) = conf {
                    self.push(Leftover {
                        item: Item::RegValue { hive, key: key.into(), name },
                        category: Category::Autostart,
                        confidence: conf,
                        reason: reason.into(),
                        size: 0,
                    });
                }
            }
        }
    }

    fn scan_app_paths(&mut self) {
        if self.dir.is_none() {
            return;
        }
        for (hive, base) in [
            (Hive::LocalMachine, r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths"),
            (Hive::CurrentUser, r"Software\Microsoft\Windows\CurrentVersion\App Paths"),
            (Hive::LocalMachine, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\App Paths"),
        ] {
            let Ok(root) = hive.key().open_subkey_with_flags(base, KEY_READ) else { continue };
            for name in root.enum_keys().flatten() {
                let Ok(k) = root.open_subkey_with_flags(&name, KEY_READ) else { continue };
                let data: String = k.get_value("").unwrap_or_default();
                if self.refers_to_dir(&data) {
                    self.push_reg(hive, format!(r"{base}\{name}"), Confidence::High, "'Run' command registration for the app");
                }
            }
        }
    }

    /// COM classes and file-type handlers whose program lives in the install folder.
    fn scan_classes(&mut self) {
        for (hive, base) in [
            (Hive::LocalMachine, r"SOFTWARE\Classes"),
            (Hive::CurrentUser, r"Software\Classes"),
            (Hive::LocalMachine, r"SOFTWARE\WOW6432Node\Classes"),
        ] {
            let Ok(root) = hive.key().open_subkey_with_flags(base, KEY_READ) else { continue };
            // CLSIDs.
            if let Ok(clsid) = root.open_subkey_with_flags("CLSID", KEY_READ) {
                for id in clsid.enum_keys().flatten() {
                    let Ok(k) = clsid.open_subkey_with_flags(&id, KEY_READ) else { continue };
                    let hit = ["InprocServer32", "LocalServer32"].iter().any(|s| {
                        k.open_subkey_with_flags(s, KEY_READ)
                            .ok()
                            .and_then(|sk| sk.get_value::<String, _>("").ok())
                            .is_some_and(|v| self.refers_to_dir(&v))
                    });
                    if hit {
                        self.push_reg(hive, format!(r"{base}\CLSID\{id}"), Confidence::High, "COM component in the install folder");
                    }
                }
            }
            // ProgIDs and Applications\<exe> with an open command into the install folder.
            for name in root.enum_keys().flatten() {
                if name.starts_with('.') || name.eq_ignore_ascii_case("CLSID") || name.eq_ignore_ascii_case("Interface") || name.eq_ignore_ascii_case("TypeLib") {
                    continue;
                }
                if name.eq_ignore_ascii_case("Applications") {
                    if let Ok(apps) = root.open_subkey_with_flags(&name, KEY_READ) {
                        for exe in apps.enum_keys().flatten() {
                            if self.open_command_hits(&apps, &exe) {
                                self.push_reg(hive, format!(r"{base}\Applications\{exe}"), Confidence::High, "'Open with' registration for the app");
                            }
                        }
                    }
                    continue;
                }
                if self.open_command_hits(&root, &name) {
                    self.push_reg(hive, format!(r"{base}\{name}"), Confidence::High, "file type handled by the app");
                }
            }
        }
    }

    fn open_command_hits(&self, parent: &RegKey, name: &str) -> bool {
        parent
            .open_subkey_with_flags(format!(r"{name}\shell\open\command"), KEY_READ)
            .ok()
            .and_then(|k| k.get_value::<String, _>("").ok())
            .is_some_and(|v| self.refers_to_dir(&v))
    }

    fn scan_services(&mut self) {
        let base = r"SYSTEM\CurrentControlSet\Services";
        let Ok(root) = Hive::LocalMachine.key().open_subkey_with_flags(base, KEY_READ) else { return };
        for name in root.enum_keys().flatten() {
            let Ok(k) = root.open_subkey_with_flags(&name, KEY_READ) else { continue };
            let image: String = k.get_value("ImagePath").unwrap_or_default();
            if image.is_empty() {
                continue;
            }
            let display: String = k.get_value("DisplayName").unwrap_or_default();
            let conf = if self.refers_to_dir(&image) {
                Some((Confidence::High, "service runs a program from the install folder"))
            } else if !image.to_lowercase().contains(r"\windows\") {
                self.matcher
                    .name_match(&name)
                    .or_else(|| self.matcher.name_match(&display))
                    .map(|_| (Confidence::Medium, "service named like the app"))
            } else {
                None
            };
            if let Some((conf, reason)) = conf {
                self.push(Leftover {
                    item: Item::Service(name),
                    category: Category::Service,
                    confidence: conf,
                    reason: reason.into(),
                    size: 0,
                });
            }
        }
    }

    fn scan_tasks(&mut self, root: &Path, dir: &Path) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let path = e.path();
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                let n = e.file_name().to_string_lossy().to_lowercase();
                if n != "microsoft" {
                    self.scan_tasks(root, &path);
                }
                continue;
            }
            let Ok(rel) = path.strip_prefix(root) else { continue };
            let task_name = format!("\\{}", rel.to_string_lossy());
            let leaf = e.file_name().to_string_lossy().to_string();
            let xml = read_utf16_or_utf8(&path);
            let command = between(&xml, "<Command>", "</Command>").unwrap_or_default();
            let conf = if !command.is_empty() && self.refers_to_dir(&command) {
                Some((Confidence::High, "task runs a program from the install folder"))
            } else {
                self.matcher.name_match(&leaf).map(|c| (c.min(Confidence::Medium), "task named like the app"))
            };
            if let Some((conf, reason)) = conf {
                self.push(Leftover {
                    item: Item::Task(task_name),
                    category: Category::Task,
                    confidence: conf,
                    reason: reason.into(),
                    size: 0,
                });
            }
        }
    }

    fn scan_firewall(&mut self) {
        if self.dir.is_none() {
            return;
        }
        let Ok(k) = Hive::LocalMachine.key().open_subkey_with_flags(remove::FIREWALL_KEY, KEY_READ) else { return };
        for (id, _) in k.enum_values().flatten() {
            let data: String = k.get_value(&id).unwrap_or_default();
            let Some(app) = between(&data, "|App=", "|") else { continue };
            if self.refers_to_dir(&app) {
                let name = between(&data, "|Name=", "|").unwrap_or_default();
                self.push(Leftover {
                    item: Item::FirewallRule { id },
                    category: Category::Firewall,
                    confidence: Confidence::High,
                    reason: format!("rule \"{name}\" for a program in the install folder"),
                    size: 0,
                });
            }
        }
    }
}

/// `steamapps\common` of every Steam library, from Steam's own `libraryfolders.vdf`.
fn steam_libraries() -> Vec<PathBuf> {
    let steam: Option<String> = Hive::CurrentUser
        .key()
        .open_subkey_with_flags(r"Software\Valve\Steam", KEY_READ)
        .ok()
        .and_then(|k| k.get_value("SteamPath").ok());
    let Some(steam) = steam else { return Vec::new() };
    let steam = PathBuf::from(steam.replace('/', "\\"));
    let mut libs = vec![steam.join(r"steamapps\common")];
    if let Ok(vdf) = fs::read_to_string(steam.join(r"steamapps\libraryfolders.vdf")) {
        for line in vdf.lines() {
            let parts: Vec<&str> = line.split('"').collect();
            // \t"path"\t\t"D:\\SteamLibrary"
            if parts.len() >= 4 && parts[1] == "path" {
                let p = PathBuf::from(parts[3].replace("\\\\", "\\")).join(r"steamapps\common");
                if !libs.iter().any(|l| norm(l) == norm(&p)) {
                    libs.push(p);
                }
            }
        }
    }
    libs.retain(|l| l.is_dir());
    libs
}

fn expand_env(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(a) = rest.find('%') {
        out.push_str(&rest[..a]);
        let after = &rest[a + 1..];
        match after.find('%') {
            Some(b) => {
                let var = &after[..b];
                match std::env::var(var) {
                    Ok(v) if !var.is_empty() => out.push_str(&v),
                    _ => {
                        out.push('%');
                        out.push_str(var);
                        out.push('%');
                    }
                }
                rest = &after[b + 1..];
            }
            None => {
                out.push_str(&rest[a..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn between(s: &str, start: &str, end: &str) -> Option<String> {
    let a = s.find(start)? + start.len();
    let b = s[a..].find(end)? + a;
    Some(s[a..b].to_string())
}

fn read_utf16_or_utf8(p: &Path) -> String {
    let Ok(bytes) = fs::read(p) else { return String::new() };
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units: Vec<u16> = bytes[2..].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(&bytes).to_string()
    }
}

/// Whether a shortcut file contains the (normalised) path, as ANSI or UTF-16 text.
fn file_mentions(path: &Path, needle_lower: &str) -> bool {
    let Ok(bytes) = fs::read(path) else { return false };
    if bytes.len() > 1 << 20 {
        return false;
    }
    let lower: Vec<u8> = bytes.iter().map(|b| b.to_ascii_lowercase()).collect();
    let n = needle_lower.as_bytes();
    if lower.windows(n.len()).any(|w| w == n) {
        return true;
    }
    let n16: Vec<u8> = needle_lower.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    lower.windows(n16.len()).any(|w| w == n16.as_slice())
}

/// Allocated size of a file or folder tree (without following links).
pub fn disk_size(p: &Path) -> u64 {
    let Ok(md) = fs::symlink_metadata(p) else { return 0 };
    if md.is_dir() && !md.file_type().is_symlink() {
        fs::read_dir(p).map(|rd| rd.flatten().map(|e| disk_size(&e.path())).sum()).unwrap_or(0)
    } else {
        md.len().div_ceil(4096) * 4096
    }
}

// ---------------------------------------------------------------- removing

#[derive(Clone, Debug)]
pub struct Outcome {
    pub item: Leftover,
    pub result: Result<(), String>,
}

pub struct Report {
    pub outcomes: Vec<Outcome>,
    pub backup_dir: PathBuf,
    /// Files and folders that could not be removed (locked), for "delete at restart".
    pub locked: Vec<PathBuf>,
}

/// Removes approved leftovers. Services go first so their files are unlocked;
/// registry-type items are backed up before removal.
pub fn remove(items: Vec<Leftover>, label: &str, permanent: bool, progress: &dyn Fn(&str)) -> Report {
    let rules = Rules::new();
    let backup = remove::backup_dir(label);
    let mut log = String::new();
    let mut outcomes = Vec::new();
    let mut locked = Vec::new();
    let mut items = items;
    items.sort_by_key(|l| match l.item {
        Item::Service(_) => 0,
        Item::Task(_) => 1,
        Item::FirewallRule { .. } => 2,
        Item::RegValue { .. } => 3,
        Item::RegKey { .. } => 4,
        Item::Path(_) => 5,
    });

    for (n, l) in items.into_iter().enumerate() {
        progress(&format!("Removing {}", l.display()));
        let file = |ext: &str| backup.join(format!("{n:03}.{ext}"));
        let result = match &l.item {
            Item::Service(name) => remove::backup_key(Hive::LocalMachine, &format!(r"SYSTEM\CurrentControlSet\Services\{name}"), &file("reg"))
                .and_then(|_| remove::delete_service(name)),
            Item::Task(name) => remove::backup_task(name, &file("xml")).and_then(|_| remove::delete_task(name)),
            Item::FirewallRule { id } => remove::backup_value(Hive::LocalMachine, remove::FIREWALL_KEY, id, &file("reg"))
                .and_then(|_| remove::delete_firewall_rule(id)),
            Item::RegValue { hive, key, name } => remove::backup_value(*hive, key, name, &file("reg"))
                .or_else(|_| remove::backup_key(*hive, key, &file("reg")))
                .and_then(|_| remove::delete_value(*hive, key, name)),
            Item::RegKey { hive, path } => {
                remove::backup_key(*hive, path, &file("reg")).and_then(|_| remove::delete_key(*hive, path))
            }
            Item::Path(p) => match rules.check(p) {
                Err(why) => Err(format!("blocked: {why}")),
                Ok(()) if !p.exists() => Ok(()),
                Ok(()) if permanent => {
                    let mut stats = DeleteStats::default();
                    remove::delete_permanently(p, &mut stats);
                    if stats.failed.is_empty() {
                        Ok(())
                    } else {
                        locked.push(p.clone());
                        Err(format!("{} items could not be removed (first: {})", stats.failed.len(), stats.failed[0].1))
                    }
                }
                Ok(()) => remove::recycle(std::slice::from_ref(p)).inspect_err(|_| locked.push(p.clone())),
            },
        };
        log.push_str(&format!(
            "{} {}  [{}]  {}\r\n",
            if result.is_ok() { "OK  " } else { "FAIL" },
            l.display(),
            l.reason,
            result.as_ref().err().cloned().unwrap_or_default()
        ));
        outcomes.push(Outcome { item: l, result });
    }
    let header = format!(
        "Disk Sweep removal log: {label}\r\n{}\r\nFiles were {}.\r\nDouble-click a .reg file to restore registry entries; import a .xml with Task Scheduler.\r\n\r\n",
        remove::timestamp(),
        if permanent { "deleted permanently" } else { "moved to the Recycle Bin" }
    );
    let _ = fs::write(backup.join("log.txt"), header + &log);
    Report { outcomes, backup_dir: backup, locked }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(name: &str, publisher: &str, dir: Option<&str>) -> Target {
        Target {
            name: name.into(),
            publisher: publisher.into(),
            install_dir: dir.map(PathBuf::from),
            uninstall_key: None,
            registered_dir: None,
            contains_apps: Vec::new(),
        }
    }

    #[test]
    fn name_matching() {
        let m = Matcher::new(&target("7-Zip 23.01 (x64)", "Igor Pavlov", Some(r"C:\Program Files\7-Zip")));
        assert_eq!(m.name_match("7-Zip"), Some(Confidence::High));
        assert_eq!(m.name_match("7zip"), Some(Confidence::High));
        assert_eq!(m.name_match("Microsoft"), None);

        let m = Matcher::new(&target("Cities: Skylines II", "Paradox Interactive", None));
        assert_eq!(m.name_match("Cities Skylines II"), Some(Confidence::High));
        assert!(m.publisher_match("Paradox Interactive"));
        assert!(m.publisher_match("Paradox"));
        assert_eq!(m.name_match("Cities"), None);

        let m = Matcher::new(&target("Notepad++ (64-bit x64)", "Notepad++ Team", Some(r"C:\Program Files\Notepad++")));
        assert_eq!(m.name_match("Notepad++"), Some(Confidence::High));
        // Windows' own Notepad is only a weak (unticked) match.
        assert_eq!(m.name_match("Notepad"), Some(Confidence::Medium));

        // Generic or tiny names never match.
        let m = Matcher::new(&target("Go", "", None));
        assert_eq!(m.name_match("Go"), None);
        assert!(m.names().is_empty());
    }

    #[test]
    fn version_stripping() {
        assert_eq!(strip_version("7-Zip 23.01 (x64)"), "7-Zip");
        assert_eq!(strip_version("Python 3.14.0 (64-bit)"), "Python");
        assert_eq!(strip_version("Node.js"), "Node.js");
        assert_eq!(strip_company_suffix("Valve Corporation"), "Valve");
    }

    #[test]
    fn env_and_between() {
        let windir = std::env::var("WINDIR").unwrap();
        assert_eq!(expand_env("%WINDIR%\\x"), format!("{windir}\\x"));
        assert_eq!(expand_env("100%"), "100%");
        assert_eq!(between("|App=C:\\a.exe|Name=X|", "|App=", "|").as_deref(), Some("C:\\a.exe"));
    }
}
