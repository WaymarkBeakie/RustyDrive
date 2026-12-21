//! Cleanup suggestions built from the scanned tree (no extra disk access).

use crate::safety::{KnownDirs, Rules};
use crate::tree::{Metric, NONE, ROOT, Tree};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const DAY: u32 = 24 * 3600;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Risk {
    /// Recreated automatically; deleting it loses nothing you made.
    Safe,
    /// Probably not needed, but look it over first.
    Review,
    /// Shown for information only (can't be deleted here).
    Info,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub node: u32,
    pub path: PathBuf,
    pub size: u64,
    pub is_dir: bool,
    /// Last modified, Unix seconds (0 = unknown).
    pub modified: u32,
    /// Ticked by default.
    pub default_on: bool,
    /// Extra detail, e.g. "Rust build output" or "used 3 days ago".
    pub note: String,
}

#[derive(Clone, Debug)]
pub struct Suggestion {
    pub title: String,
    pub why: String,
    pub risk: Risk,
    pub items: Vec<Item>,
    /// For `Risk::Info`: the size it refers to.
    pub info_size: u64,
}

impl Suggestion {
    pub fn size(&self) -> u64 {
        if self.risk == Risk::Info { self.info_size } else { self.items.iter().map(|i| i.size).sum() }
    }
}

pub fn now() -> u32 {
    crate::walk::unix_secs(std::time::SystemTime::now())
}

pub fn age_text(modified: u32, now: u32) -> String {
    if modified == 0 {
        return String::new();
    }
    let days = now.saturating_sub(modified) / DAY;
    match days {
        0 => "changed today".into(),
        1 => "changed yesterday".into(),
        2..=60 => format!("changed {days} days ago"),
        61..=729 => format!("changed {} months ago", days / 30),
        _ => format!("changed {} years ago", days / 365),
    }
}

struct Ctx<'a> {
    tree: &'a Tree,
    metric: Metric,
    rules: &'a Rules,
    now: u32,
    /// Nodes already offered by an earlier suggestion.
    taken: HashSet<u32>,
}

impl Ctx<'_> {
    fn at(&self, p: &Path) -> Option<u32> {
        self.tree.find(p).filter(|&n| self.tree.node(n).parent != NONE || n == ROOT)
    }

    fn child(&self, n: u32, name: &str) -> Option<u32> {
        self.tree.children(n).iter().copied().find(|&c| self.tree.name(c).eq_ignore_ascii_case(name))
    }

    fn rel(&self, n: u32, rel: &str) -> Option<u32> {
        rel.split('\\').try_fold(n, |cur, part| self.child(cur, part))
    }

    fn item(&mut self, n: u32, default_on: bool, note: impl Into<String>) -> Option<Item> {
        if self.taken.contains(&n) || self.tree.value(n, self.metric) == 0 {
            return None;
        }
        let path = self.tree.path(n);
        self.rules.check(&path).ok()?;
        self.taken.insert(n);
        let node = self.tree.node(n);
        Some(Item {
            node: n,
            path,
            size: self.tree.value(n, self.metric),
            is_dir: node.is_dir,
            modified: node.modified,
            default_on,
            note: note.into(),
        })
    }

    /// The folder's contents as items (for folders that must stay, like Temp).
    fn contents(&mut self, n: u32, skip_recent_days: u32, default_on: bool) -> Vec<Item> {
        let cutoff = self.now.saturating_sub(skip_recent_days * DAY);
        let kids: Vec<u32> = self.tree.children(n).to_vec();
        kids.into_iter()
            .filter_map(|c| {
                let m = self.tree.node(c).modified;
                let recent = skip_recent_days > 0 && m > cutoff;
                let on = default_on && !recent;
                let note = if recent { "in use recently; may still be needed".to_string() } else { String::new() };
                self.item(c, on, note)
            })
            .collect()
    }

    fn folder_or_contents(&mut self, n: u32, default_on: bool) -> Vec<Item> {
        let path = self.tree.path(n);
        if self.rules.check(&path).is_ok() {
            self.item(n, default_on, "").into_iter().collect()
        } else {
            self.contents(n, 0, default_on)
        }
    }
}

fn push(out: &mut Vec<Suggestion>, title: &str, why: &str, risk: Risk, mut items: Vec<Item>) {
    if items.is_empty() {
        return;
    }
    items.sort_by_key(|i| std::cmp::Reverse(i.size));
    let s = Suggestion { title: title.into(), why: why.into(), risk, items, info_size: 0 };
    if s.size() >= 1024 * 1024 {
        out.push(s);
    }
}

pub fn suggest(tree: &Tree, metric: Metric, rules: &Rules) -> Vec<Suggestion> {
    let k = KnownDirs::get();
    let mut c = Ctx { tree, metric, rules, now: now(), taken: HashSet::new() };
    let mut out = Vec::new();
    let windir = PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into()));
    let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default());
    let local = k.local.clone().unwrap_or_default();
    let roaming = k.roaming.clone().unwrap_or_default();
    let local_low = k.local_low.clone().unwrap_or_default();
    let program_data = k.program_data.clone().unwrap_or_default();

    // ---------------------------------------------------------------- temporary files
    let mut items = Vec::new();
    for t in [k.temp.clone(), Some(windir.join("Temp"))].into_iter().flatten() {
        if let Some(n) = c.at(&t) {
            items.extend(c.contents(n, 1, true));
        }
    }
    push(&mut out, "Temporary files",
        "Files programs left in the Temp folders. Programs create these while running and should delete them afterwards. Items changed in the last day are left unticked because a running program may still be using them; anything in use is skipped.",
        Risk::Safe, items);

    // ---------------------------------------------------------------- Windows Update
    let mut items = Vec::new();
    if let Some(n) = c.at(&windir.join(r"SoftwareDistribution\Download")) {
        items.extend(c.contents(n, 0, true));
    }
    push(&mut out, "Windows Update downloads",
        "Update files Windows has already downloaded and installed. Windows downloads them again if it ever needs them.",
        Risk::Safe, items);

    // ---------------------------------------------------------------- crash dumps
    let mut items = Vec::new();
    if let Some(n) = c.at(&windir.join("MEMORY.DMP")) {
        items.extend(c.item(n, true, "full system crash dump"));
    }
    for p in [windir.join("Minidump"), windir.join("LiveKernelReports"), local.join("CrashDumps")] {
        if let Some(n) = c.at(&p) {
            items.extend(c.contents(n, 0, true));
        }
    }
    for sub in ["ReportArchive", "ReportQueue", "Temp"] {
        if let Some(n) = c.at(&program_data.join(r"Microsoft\Windows\WER").join(sub)) {
            items.extend(c.contents(n, 0, true));
        }
    }
    push(&mut out, "Crash dumps and error reports",
        "Memory dumps and reports written when Windows or a program crashed. They are only useful for diagnosing those crashes.",
        Risk::Safe, items);

    // ---------------------------------------------------------------- browser caches
    let mut items = Vec::new();
    let chromium = [
        (local.join(r"Google\Chrome\User Data"), "Chrome"),
        (local.join(r"Microsoft\Edge\User Data"), "Edge"),
        (local.join(r"BraveSoftware\Brave-Browser\User Data"), "Brave"),
        (local.join(r"Vivaldi\User Data"), "Vivaldi"),
        (roaming.join(r"Opera Software\Opera Stable"), "Opera"),
        (roaming.join(r"Opera Software\Opera GX Stable"), "Opera GX"),
    ];
    let cache_dirs = ["Cache", "Code Cache", "GPUCache", "DawnCache", "DawnGraphiteCache", "DawnWebGPUCache", r"Service Worker\CacheStorage", r"Service Worker\ScriptCache"];
    for (root, browser) in chromium {
        let Some(ud) = c.at(&root) else { continue };
        for shared in ["ShaderCache", "GrShaderCache", "GraphiteDawnCache", "component_crx_cache"] {
            if let Some(n) = c.child(ud, shared) {
                items.extend(c.item(n, true, browser.to_string()));
            }
        }
        let mut profiles: Vec<u32> = vec![ud]; // Opera keeps the profile at the top
        profiles.extend(tree.children(ud).iter().copied().filter(|&p| {
            let n = tree.name(p);
            tree.node(p).is_dir && (n == "Default" || n.starts_with("Profile ") || n == "Guest Profile" || n == "System Profile")
        }));
        for p in profiles {
            for d in cache_dirs {
                if let Some(n) = c.rel(p, d) {
                    let prof = if p == ud { String::new() } else { format!(" ({})", tree.name(p)) };
                    items.extend(c.item(n, true, format!("{browser}{prof}")));
                }
            }
        }
    }
    if let Some(ff) = c.at(&local.join(r"Mozilla\Firefox\Profiles")) {
        for p in tree.children(ff).to_vec() {
            for d in ["cache2", "startupCache", "thumbnails"] {
                if let Some(n) = c.child(p, d) {
                    items.extend(c.item(n, true, "Firefox"));
                }
            }
        }
    }
    push(&mut out, "Browser caches",
        "Copies of web pages, images and scripts that browsers keep to load sites faster. Your history, passwords, bookmarks and logins are not touched. Close the browser first; pages load a little slower until the cache refills.",
        Risk::Safe, items);

    // ---------------------------------------------------------------- app caches
    let mut items = Vec::new();
    let electron_caches = ["Cache", "Code Cache", "GPUCache", "DawnCache", "DawnGraphiteCache", r"Service Worker\CacheStorage", "CachedData", "CachedExtensionVSIXs"];
    for (dir, app) in [
        (roaming.join("discord"), "Discord"),
        (roaming.join("Code"), "VS Code"),
        (roaming.join("Cursor"), "Cursor"),
        (roaming.join("Slack"), "Slack"),
        (roaming.join(r"Microsoft\Teams"), "Teams (classic)"),
        (roaming.join("Spotify"), "Spotify"),
        (roaming.join("obsidian"), "Obsidian"),
        (roaming.join("Figma"), "Figma"),
        (roaming.join("Claude"), "Claude"),
        (roaming.join("Notion"), "Notion"),
    ] {
        if let Some(root) = c.at(&dir) {
            for d in electron_caches {
                if let Some(n) = c.rel(root, d) {
                    items.extend(c.item(n, true, app));
                }
            }
        }
    }
    for (p, app) in [
        (local.join(r"Spotify\Data"), "Spotify"),
        (local.join(r"Steam\htmlcache"), "Steam"),
        (local.join(r"EpicGamesLauncher\Saved\webcache"), "Epic Games"),
        (local.join(r"EpicGamesLauncher\Saved\webcache_4430"), "Epic Games"),
        (local.join(r"EpicGamesLauncher\Saved\webcache_4147"), "Epic Games"),
        (local.join(r"Microsoft\Windows\INetCache"), "Windows / Internet Explorer"),
        (local.join(r"Microsoft\Windows\Explorer"), "Windows thumbnail cache"),
    ] {
        if let Some(n) = c.at(&p) {
            items.extend(c.folder_or_contents(n, true).into_iter().map(|mut i| {
                i.note = app.into();
                i
            }));
        }
    }
    push(&mut out, "App caches",
        "Caches kept by desktop apps (chat apps, editors, launchers) and Windows' thumbnail cache. The apps rebuild them; nothing you made is stored here. Close the apps first.",
        Risk::Safe, items);

    // ---------------------------------------------------------------- shader caches
    let mut items = Vec::new();
    for (p, what) in [
        (local.join("D3DSCache"), "DirectX shader cache"),
        (local.join(r"NVIDIA\DXCache"), "NVIDIA DirectX shader cache"),
        (local.join(r"NVIDIA\GLCache"), "NVIDIA OpenGL shader cache"),
        (local_low.join(r"NVIDIA\PerDriverVersion\DXCache"), "NVIDIA shader cache"),
        (local.join(r"AMD\DxCache"), "AMD DirectX shader cache"),
        (local.join(r"AMD\DxcCache"), "AMD shader cache"),
        (local.join(r"AMD\GLCache"), "AMD OpenGL shader cache"),
        (local.join(r"AMD\VkCache"), "AMD Vulkan shader cache"),
        (local.join(r"Intel\ShaderCache"), "Intel shader cache"),
    ] {
        if let Some(n) = c.at(&p) {
            items.extend(c.folder_or_contents(n, true).into_iter().map(|mut i| {
                i.note = what.into();
                i
            }));
        }
    }
    push(&mut out, "Graphics shader caches",
        "Compiled graphics shaders. Games and apps rebuild them as needed; the first launch afterwards may stutter briefly while that happens.",
        Risk::Safe, items);

    // ---------------------------------------------------------------- package manager caches
    let mut items = Vec::new();
    for (p, what) in [
        (local.join(r"pip\cache"), "pip download cache"),
        (local.join(r"uv\cache"), "uv download cache"),
        (local.join("npm-cache"), "npm download cache"),
        (local.join(r"Yarn\Cache"), "Yarn download cache"),
        (local.join(r"NuGet\v3-cache"), "NuGet HTTP cache"),
        (local.join(r"NuGet\plugins-cache"), "NuGet plugin cache"),
        (local.join("go-build"), "Go build cache"),
        (local.join(r"Microsoft\vscode-cpptools\ipch"), "VS Code C++ IntelliSense cache"),
        (local.join(r"JetBrains\Transient"), "JetBrains caches"),
        (home.join(r".cargo\registry\cache"), "Cargo downloaded crates"),
        (home.join(r".cargo\registry\src"), "Cargo unpacked crate sources"),
        (home.join(r".cargo\git\checkouts"), "Cargo git checkouts"),
        (home.join(r".gradle\caches"), "Gradle caches"),
        (home.join(r".cache\pip"), "pip download cache"),
        (home.join(r".m2\repository"), "Maven repository cache"),
    ] {
        if let Some(n) = c.at(&p) {
            items.extend(c.folder_or_contents(n, true).into_iter().map(|mut i| {
                i.note = what.into();
                i
            }));
        }
    }
    push(&mut out, "Developer download caches",
        "Packages that package managers downloaded. They are fetched again automatically the next time a project needs them (which needs an internet connection).",
        Risk::Safe, items);

    // ---------------------------------------------------------------- build output (project folders)
    let mut items = Vec::new();
    let excluded: Vec<PathBuf> = [Some(program_data.clone()), Some(windir.clone()), k.local.clone(), k.roaming.clone(), k.local_low.clone()]
        .into_iter()
        .flatten()
        .chain(k.program_files.iter().cloned())
        .collect();
    let excluded_nodes: HashSet<u32> = excluded.iter().filter_map(|p| c.at(p)).collect();
    let mut stack = vec![ROOT];
    while let Some(n) = stack.pop() {
        if excluded_nodes.contains(&n) {
            continue;
        }
        let name = tree.name(n);
        // Dot-folders (.vscode, .cursor, .rustup, .git, ...) hold installed tools and extensions.
        if n != ROOT && (name.starts_with('$') || name.starts_with('.') || name.eq_ignore_ascii_case("steamapps")) {
            continue;
        }
        // Generated folders inside engines, venvs and package caches belong to that software.
        if c.rel(n, r"Engine\Build\Build.version").is_some()
            || c.child(n, "pyvenv.cfg").is_some()
            || name.eq_ignore_ascii_case("site-packages")
            || name.eq_ignore_ascii_case(".uvcache")
            || name.eq_ignore_ascii_case(".cache")
        {
            continue;
        }
        let kids = tree.children(n);
        let has = |f: &dyn Fn(&str) -> bool| kids.iter().any(|&k| f(tree.name(k)));
        let mut found: Vec<(u32, &str)> = Vec::new();
        // Rust
        if let Some(t) = c.child(n, "target")
            && (c.child(t, "CACHEDIR.TAG").is_some() || c.child(t, ".rustc_info.json").is_some())
        {
            found.push((t, "Rust build output (cargo clean)"));
        }
        // Node
        if has(&|s| s.eq_ignore_ascii_case("package.json"))
            && let Some(m) = c.child(n, "node_modules")
        {
            found.push((m, "Node packages (npm install restores them)"));
        }
        // Unreal Engine project or plugin
        if has(&|s| s.to_ascii_lowercase().ends_with(".uproject") || s.to_ascii_lowercase().ends_with(".uplugin")) {
            for d in ["Intermediate", "DerivedDataCache", r"Saved\Autosaves", r"Saved\Crashes", r"Saved\Logs"] {
                if let Some(x) = c.rel(n, d) {
                    found.push((x, "Unreal Engine generated files (rebuilt on next open)"));
                }
            }
        }
        // Visual Studio / .NET
        if has(&|s| s.to_ascii_lowercase().ends_with(".sln") || s.to_ascii_lowercase().ends_with(".slnx"))
            && let Some(x) = c.child(n, ".vs")
        {
            found.push((x, "Visual Studio cache (IntelliSense database, rebuilt on open)"));
        }
        if has(&|s| { let l = s.to_ascii_lowercase(); l.ends_with(".csproj") || l.ends_with(".vbproj") || l.ends_with(".fsproj") }) {
            for d in ["bin", "obj"] {
                if let Some(x) = c.child(n, d) {
                    found.push((x, ".NET build output"));
                }
            }
        }
        // CMake
        for &k in kids {
            if tree.node(k).is_dir && c.child(k, "CMakeCache.txt").is_some() {
                found.push((k, "CMake build folder"));
            }
        }
        // Python
        if let Some(x) = c.child(n, "__pycache__") {
            found.push((x, "Python bytecode cache"));
        }
        for d in [".pytest_cache", ".mypy_cache", ".ruff_cache", ".next", ".nuxt", ".parcel-cache", ".turbo", ".gradle"] {
            if let Some(x) = c.child(n, d) {
                found.push((x, "tool cache"));
            }
        }
        let skip: HashSet<u32> = found.iter().map(|f| f.0).collect();
        for (x, what) in found {
            let m = tree.node(x).modified;
            let recent = m > c.now.saturating_sub(14 * DAY);
            let age = age_text(m, c.now);
            let note = if recent { format!("{what} · {age}; the project is in active use") } else { format!("{what} · {age}") };
            items.extend(c.item(x, false, note));
        }
        for &k in kids {
            if tree.node(k).is_dir && !skip.contains(&k) && !tree.name(k).eq_ignore_ascii_case("node_modules") {
                stack.push(k);
            }
        }
    }
    items.retain(|i| i.size >= 10 * 1024 * 1024 || i.note.starts_with("Rust") || i.note.starts_with("Node"));
    push(&mut out, "Build output in your projects",
        "Files compilers, game engines and package managers generate inside project folders. Your source code is not included. They are rebuilt or re-downloaded the next time you build or open the project, which can take a while for big projects. Nothing is ticked: pick the projects you're not working on.",
        Risk::Review, items);

    // ---------------------------------------------------------------- old downloads
    let mut items = Vec::new();
    let downloads = home.join("Downloads");
    if let Some(dl) = c.at(&downloads) {
        let cutoff = c.now.saturating_sub(30 * DAY);
        for x in tree.children(dl).to_vec() {
            let n = tree.node(x);
            let name = tree.name(x).to_ascii_lowercase();
            let ext = name.rsplit('.').next().unwrap_or("");
            let installer = !n.is_dir
                && matches!(ext, "exe" | "msi" | "msix" | "msixbundle" | "appx" | "zip" | "7z" | "rar" | "iso" | "img" | "dmg" | "tar" | "gz" | "xz" | "zst");
            if installer && n.modified != 0 && n.modified < cutoff {
                let what = if matches!(ext, "exe" | "msi" | "msix" | "msixbundle" | "appx") { "installer" } else { "archive / disk image" };
                let note = format!("{what} · {}", age_text(n.modified, c.now));
                items.extend(c.item(x, false, note));
            }
        }
    }
    push(&mut out, "Old installers and archives in Downloads",
        "Installers, zip files and disk images you downloaded more than a month ago. Once a program is installed or an archive extracted, the download is usually no longer needed.",
        Risk::Review, items);

    // ---------------------------------------------------------------- large old files
    let mut items = Vec::new();
    let mut big: Vec<u32> = Vec::new();
    let cutoff = c.now.saturating_sub(365 * DAY);
    let mut stack = vec![ROOT];
    while let Some(n) = stack.pop() {
        if excluded_nodes.contains(&n) {
            continue;
        }
        let node = tree.node(n);
        let name = tree.name(n);
        if node.is_dir {
            let system = name.starts_with('$') || name.eq_ignore_ascii_case("steamapps") || name.eq_ignore_ascii_case("System Volume Information");
            if (n == ROOT || !system) && tree.value(n, metric) >= 500 * 1024 * 1024 {
                stack.extend_from_slice(tree.children(n));
            }
        } else if tree.value(n, metric) >= 500 * 1024 * 1024 && node.modified != 0 && node.modified < cutoff {
            big.push(n);
        }
    }
    big.sort_by_key(|&n| std::cmp::Reverse(tree.value(n, metric)));
    for n in big.into_iter().take(200) {
        let note = age_text(tree.node(n).modified, c.now);
        items.extend(c.item(n, false, note));
    }
    push(&mut out, "Large files not changed in over a year",
        "Files over 500 MB that haven't been modified for a year (outside Program Files, AppData and game libraries). These may be old videos, backups, disk images or downloads. Only you can tell whether they're still needed.",
        Risk::Review, items);

    // ---------------------------------------------------------------- previous Windows installation
    let sys_drive = PathBuf::from(format!("{}\\", std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into())));
    if let Some(n) = c.at(&sys_drive.join("Windows.old")) {
        let items: Vec<Item> = c.item(n, false, "previous Windows installation").into_iter().collect();
        push(&mut out, "Previous Windows installation (Windows.old)",
            "Kept after a Windows upgrade so you can go back to the previous version. Once you're happy with the upgrade it can go. If removal fails, use Settings > System > Storage > Temporary files > \"Previous Windows installation(s)\".",
            Risk::Review, items);
    }

    // ---------------------------------------------------------------- info only
    if let Some(n) = c.at(&sys_drive.join("hiberfil.sys")) {
        let size = tree.value(n, metric);
        if size > 0 {
            out.push(Suggestion {
                title: "Hibernation file (hiberfil.sys)".into(),
                why: "Windows reserves this for hibernation and Fast Startup. It can't be deleted as a file. If you never hibernate, turning hibernation off removes it: run `powercfg /h off` in an administrator terminal (`powercfg /h on` brings it back). Fast Startup is turned off with it.".into(),
                risk: Risk::Info,
                items: Vec::new(),
                info_size: size,
            });
        }
    }

    // Safe first, then by size.
    out.sort_by_key(|s| (s.risk != Risk::Safe, s.risk == Risk::Info, std::cmp::Reverse(s.size())));
    out
}

/// Removes items whose node is gone from the tree (after a deletion), keeping the rest.
pub fn prune(list: &mut Vec<Suggestion>, tree: &Tree) {
    for s in list.iter_mut() {
        s.items.retain(|i| tree.find(&i.path) == Some(i.node) && tree.node(i.node).parent != NONE);
    }
    list.retain(|s| s.risk == Risk::Info || !s.items.is_empty());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan;
    use std::fs;

    #[test]
    fn finds_build_output_but_not_source() {
        let d = std::env::temp_dir().join(format!("rustydrive_suggest_{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let rust = d.join("proj_rust");
        fs::create_dir_all(rust.join(r"target\debug")).unwrap();
        fs::write(rust.join("Cargo.toml"), "[package]").unwrap();
        fs::write(rust.join(r"target\CACHEDIR.TAG"), "x").unwrap();
        fs::write(rust.join(r"target\debug\big.rlib"), vec![0u8; 700_000]).unwrap();
        fs::create_dir_all(rust.join("src")).unwrap();
        fs::write(rust.join(r"src\main.rs"), "fn main(){}").unwrap();
        // A folder named "target" that is NOT build output.
        let other = d.join("photos");
        fs::create_dir_all(other.join("target")).unwrap();
        fs::write(other.join(r"target\keep.jpg"), vec![0u8; 700_000]).unwrap();
        let node = d.join("web");
        fs::create_dir_all(node.join(r"node_modules\lodash")).unwrap();
        fs::write(node.join("package.json"), "{}").unwrap();
        fs::write(node.join(r"node_modules\lodash\index.js"), vec![0u8; 700_000]).unwrap();

        let r = scan::scan_folder(&d, &scan::Progress::default()).unwrap();
        let s = suggest(&r.tree, Metric::Logical, &Rules::new());
        let build = s.iter().find(|s| s.title.starts_with("Build output")).expect("build output suggestion");
        let paths: Vec<String> = build.items.iter().map(|i| i.path.strip_prefix(&d).unwrap().display().to_string()).collect();
        assert!(paths.contains(&r"proj_rust\target".to_string()), "{paths:?}");
        assert!(paths.contains(&r"web\node_modules".to_string()), "{paths:?}");
        assert!(!paths.iter().any(|p| p.starts_with("photos") || p.contains("src")), "{paths:?}");
        assert!(build.items.iter().all(|i| !i.default_on));
        let _ = fs::remove_dir_all(&d);
    }
}
