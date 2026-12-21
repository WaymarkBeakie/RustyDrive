//! Paths that must never be deleted.

use std::path::{Path, PathBuf};

/// A normalised, comparable form: lowercase, backslashes, no trailing separator.
pub fn norm(p: &Path) -> String {
    let mut s = p.to_string_lossy().replace('/', "\\");
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = rest.to_string();
    }
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    s.to_lowercase()
}

/// `child` is strictly inside `parent` (both normalised).
pub fn is_inside(child: &str, parent: &str) -> bool {
    let parent = parent.trim_end_matches('\\');
    child.len() > parent.len() + 1 && child.starts_with(parent) && child.as_bytes()[parent.len()] == b'\\'
}

pub fn is_same_or_inside(child: &str, parent: &str) -> bool {
    child == parent.trim_end_matches('\\') || is_inside(child, parent)
}

fn env_path(var: &str) -> Option<String> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(|v| norm(Path::new(&v)))
}

pub struct Rules {
    /// Folders that must not be deleted themselves, nor anything containing them.
    keep: Vec<String>,
    /// Folders whose entire contents are off limits, with the reason shown to the user.
    sealed: Vec<(String, &'static str)>,
    /// Exceptions inside sealed folders (contents only).
    allowed_inside: Vec<String>,
    /// Individual allowed files inside sealed folders.
    allowed_files: Vec<String>,
}

impl Rules {
    pub fn new() -> Rules {
        let windir = env_path("WINDIR").unwrap_or_else(|| r"c:\windows".into());
        let system_drive = env_path("SystemDrive").unwrap_or_else(|| "c:".into());
        let pf = env_path("ProgramFiles").unwrap_or_else(|| format!(r"{system_drive}\program files"));
        let pf86 = env_path("ProgramFiles(x86)").unwrap_or_else(|| format!(r"{system_drive}\program files (x86)"));
        let pd = env_path("ProgramData").unwrap_or_else(|| format!(r"{system_drive}\programdata"));
        let users = format!(r"{system_drive}\users");

        let mut keep: Vec<String> = vec![
            windir.clone(),
            pf.clone(),
            pf86.clone(),
            format!(r"{pf}\common files"),
            format!(r"{pf86}\common files"),
            pd.clone(),
            format!(r"{pd}\microsoft"),
            users.clone(),
            format!(r"{users}\public"),
            format!(r"{users}\default"),
            format!(r"{users}\all users"),
            format!(r"{system_drive}\documents and settings"),
            format!(r"{system_drive}\recovery"),
            format!(r"{system_drive}\boot"),
            format!(r"{system_drive}\efi"),
        ];
        // Every user profile, and the standard folders inside the current one.
        if let Ok(rd) = std::fs::read_dir(&users) {
            for e in rd.flatten() {
                keep.push(norm(&e.path()));
            }
        }
        if let Some(home) = env_path("USERPROFILE") {
            for sub in [
                "appdata", r"appdata\local", r"appdata\roaming", r"appdata\locallow", r"appdata\local\temp",
                r"appdata\local\programs", r"appdata\local\microsoft", r"appdata\roaming\microsoft",
                "desktop", "documents", "downloads", "pictures", "music", "videos", "favorites", "links",
                "saved games", "contacts", "searches", "onedrive", r"documents\my games",
                r"appdata\roaming\microsoft\windows\start menu",
                r"appdata\roaming\microsoft\windows\start menu\programs",
                r"appdata\roaming\microsoft\windows\start menu\programs\startup",
            ] {
                keep.push(format!(r"{home}\{sub}"));
            }
        }
        keep.push(format!(r"{pd}\microsoft\windows\start menu"));
        keep.push(format!(r"{pd}\microsoft\windows\start menu\programs"));
        keep.push(format!(r"{pd}\microsoft\windows\start menu\programs\startup"));

        let mut sealed: Vec<(String, &'static str)> = vec![
            (windir.clone(), "it is part of Windows"),
            (format!(r"{pf}\windowsapps"), "Store apps must be removed from Settings > Apps"),
            (format!(r"{pf}\modifiablewindowsapps"), "Store apps must be removed from Settings > Apps"),
            (format!(r"{pd}\microsoft"), "it holds Windows and Microsoft system data"),
            (format!(r"{system_drive}\recovery"), "it is the Windows recovery environment"),
            (format!(r"{system_drive}\boot"), "the PC needs it to start"),
            (format!(r"{system_drive}\efi"), "the PC needs it to start"),
            (format!(r"{system_drive}\$windows.~ws"), "it belongs to Windows Setup"),
        ];
        for pfx in [&pf, &pf86] {
            for comp in [
                "windows defender", "windows defender advanced threat protection", "windows mail",
                "windows media player", "windows multimedia platform", "windows nt", "windows photo viewer",
                "windows portable devices", "windows security", "windows sidebar", "windowspowershell",
                "internet explorer", "microsoft update health tools", "common files\\microsoft shared",
                "reference assemblies", "msbuild",
            ] {
                sealed.push((format!(r"{pfx}\{comp}"), "it is a Windows component"));
            }
        }

        let allowed_inside = vec![
            format!(r"{windir}\temp"),
            format!(r"{windir}\livekernelreports"),
            format!(r"{windir}\minidump"),
            format!(r"{windir}\softwaredistribution\download"),
            format!(r"{windir}\logs\cbs"),
            format!(r"{pd}\microsoft\windows\wer"),
        ];
        let allowed_files = vec![format!(r"{windir}\memory.dmp")];

        Rules { keep, sealed, allowed_inside, allowed_files }
    }

    /// Folders whose whole contents are off limits (normalised, lower case).
    pub fn sealed_paths(&self) -> Vec<String> {
        self.sealed.iter().map(|(s, _)| s.clone()).collect()
    }

    /// `Ok` if `path` may be deleted, otherwise why not.
    pub fn check(&self, path: &Path) -> Result<(), String> {
        let p = norm(path);
        if p.len() <= 3 || !p.contains('\\') || p.ends_with(':') {
            return Err("it is a whole drive".into());
        }
        if Path::new(&p).parent().is_some_and(|par| norm(par).len() <= 3) {
            // Top level of a drive: system files and folders.
            let name = Path::new(&p).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            match name.as_str() {
                "pagefile.sys" => return Err("it is the Windows page file. Change its size in System > About > Advanced system settings > Performance".into()),
                "swapfile.sys" => return Err("it is the Windows swap file and is managed by Windows".into()),
                "hiberfil.sys" => return Err("it is the hibernation file. Run `powercfg /h off` in an admin terminal to remove it".into()),
                "system volume information" => return Err("it holds restore points and shadow copies. Manage them in System Protection settings".into()),
                "$recycle.bin" => return Err("it is the Recycle Bin. Use \"Empty Recycle Bin\" instead".into()),
                "bootmgr" | "bootnxt" | "dumpstack.log" | "dumpstack.log.tmp" => return Err("the PC needs it to start".into()),
                n if n.starts_with('$') => return Err("it is an NTFS or Windows system file".into()),
                _ => {}
            }
        }
        for k in &self.keep {
            if p == *k {
                return Err("it is a Windows or user-profile folder that must stay (its contents can be removed)".into());
            }
            if is_inside(k, &p) {
                return Err(format!("it contains a folder Windows needs ({k})"));
            }
        }
        if self.allowed_files.contains(&p) || self.allowed_inside.iter().any(|a| is_inside(&p, a)) {
            return Ok(());
        }
        for (s, why) in &self.sealed {
            if is_same_or_inside(&p, s) {
                return Err(why.to_string());
            }
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent() {
                let d = norm(dir);
                if is_same_or_inside(&d, &p) {
                    return Err("Disk Sweep itself is running from there".into());
                }
            }
        Ok(())
    }
}

impl Default for Rules {
    fn default() -> Self {
        Rules::new()
    }
}

/// Windows and system items in `tree`, hidden from the treemap unless the user asks for them.
/// Store app folders stay visible: games and apps installed from the Store live there.
pub fn system_nodes(tree: &crate::tree::Tree) -> Vec<u32> {
    use crate::tree::ROOT;
    let mut out = Vec::new();
    for s in Rules::new().sealed_paths() {
        if s.ends_with("windowsapps") {
            continue;
        }
        if let Some(n) = tree.find(Path::new(&s)) {
            out.push(n);
        }
    }
    if norm(&tree.root_path).len() <= 3 {
        for &c in tree.children(ROOT) {
            let name = tree.name(c).to_lowercase();
            let system = matches!(
                name.as_str(),
                "pagefile.sys" | "hiberfil.sys" | "swapfile.sys" | "system volume information" | "recovery" | "boot" | "efi"
                    | "bootmgr" | "bootnxt" | "dumpstack.log" | "dumpstack.log.tmp" | "config.msi" | "perflogs"
                    | "documents and settings" | "msocache"
            ) || (name.starts_with('$') && name != "$recycle.bin");
            if system {
                out.push(c);
            }
        }
    }
    out.retain(|&n| n != ROOT);
    out.sort_unstable();
    out.dedup();
    out
}

/// Where per-app data commonly lives; used by the leftover finder.
pub struct KnownDirs {
    pub program_files: Vec<PathBuf>,
    pub common_files: Vec<PathBuf>,
    pub roaming: Option<PathBuf>,
    pub local: Option<PathBuf>,
    pub local_low: Option<PathBuf>,
    pub local_programs: Option<PathBuf>,
    pub program_data: Option<PathBuf>,
    pub temp: Option<PathBuf>,
    pub documents: Option<PathBuf>,
    pub saved_games: Option<PathBuf>,
    pub start_menus: Vec<PathBuf>,
    pub desktops: Vec<PathBuf>,
}

impl KnownDirs {
    pub fn get() -> KnownDirs {
        let ev = |v: &str| std::env::var_os(v).filter(|s| !s.is_empty()).map(PathBuf::from);
        let home = ev("USERPROFILE");
        let local = ev("LOCALAPPDATA");
        let roaming = ev("APPDATA");
        let pd = ev("ProgramData");
        let pf: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"]
            .iter()
            .filter_map(|v| ev(v))
            .fold(Vec::new(), |mut acc, p| {
                if !acc.iter().any(|a: &PathBuf| norm(a) == norm(&p)) {
                    acc.push(p);
                }
                acc
            });
        let common_files = pf.iter().map(|p| p.join("Common Files")).collect();
        let mut start_menus = Vec::new();
        if let Some(r) = &roaming {
            start_menus.push(r.join(r"Microsoft\Windows\Start Menu\Programs"));
        }
        if let Some(p) = &pd {
            start_menus.push(p.join(r"Microsoft\Windows\Start Menu\Programs"));
        }
        let mut desktops = Vec::new();
        if let Some(h) = &home {
            desktops.push(h.join("Desktop"));
            desktops.push(h.join(r"OneDrive\Desktop"));
        }
        if let Some(p) = ev("PUBLIC") {
            desktops.push(p.join("Desktop"));
        }
        KnownDirs {
            program_files: pf,
            common_files,
            local_low: local.as_ref().and_then(|l| l.parent().map(|p| p.join("LocalLow"))),
            local_programs: local.as_ref().map(|l| l.join("Programs")),
            roaming,
            local,
            program_data: pd,
            temp: ev("TEMP"),
            documents: home.as_ref().map(|h| h.join("Documents")),
            saved_games: home.as_ref().map(|h| h.join("Saved Games")),
            start_menus,
            desktops,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_system_locations() {
        let r = Rules::new();
        let win = std::env::var("WINDIR").unwrap();
        assert!(r.check(Path::new("C:\\")).is_err());
        assert!(r.check(Path::new(&win)).is_err());
        assert!(r.check(&Path::new(&win).join("System32")).is_err());
        assert!(r.check(&Path::new(&win).join(r"Temp\foo.tmp")).is_ok());
        assert!(r.check(&Path::new(&win).join(r"LiveKernelReports\x.dmp")).is_ok());
        assert!(r.check(&Path::new(&win).join("LiveKernelReports")).is_err());
        assert!(r.check(Path::new(r"C:\Program Files")).is_err());
        assert!(r.check(Path::new(r"C:\Program Files\SomeApp")).is_ok());
        assert!(r.check(Path::new(r"C:\Program Files\WindowsApps\x")).is_err());
        assert!(r.check(Path::new(r"C:\hiberfil.sys")).is_err());
        assert!(r.check(Path::new(r"C:\$MFT")).is_err());
        assert!(r.check(Path::new(r"C:\Users")).is_err());
        let home = std::env::var("USERPROFILE").unwrap();
        assert!(r.check(Path::new(&home)).is_err());
        assert!(r.check(&Path::new(&home).join("AppData")).is_err());
        assert!(r.check(&Path::new(&home).join(r"AppData\Local\SomeApp")).is_ok());
        assert!(r.check(Path::new(r"D:\Games\Old")).is_ok());
        assert!(r.check(Path::new(r"D:\")).is_err());
    }

    #[test]
    fn inside() {
        assert!(is_inside(r"c:\a\b", r"c:\a"));
        assert!(!is_inside(r"c:\ab", r"c:\a"));
        assert!(!is_inside(r"c:\a", r"c:\a"));
        assert!(is_same_or_inside(r"c:\a", r"c:\a\"));
    }
}
