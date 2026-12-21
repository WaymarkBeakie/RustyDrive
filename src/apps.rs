//! Installed programs (from the registry's Uninstall lists) and running their uninstallers.

use crate::remove::Hive;
use crate::safety::{self, norm};
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JobObjectBasicAccountingInformation, QueryInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CreateProcessW, PROCESS_INFORMATION, ResumeThread, STARTUPINFOW,
};
use winreg::RegKey;
use winreg::enums::KEY_READ;

pub const UNINSTALL_KEYS: [(Hive, &str); 3] = [
    (Hive::LocalMachine, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
    (Hive::LocalMachine, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
    (Hive::CurrentUser, r"Software\Microsoft\Windows\CurrentVersion\Uninstall"),
];

#[derive(Clone, Debug)]
pub struct InstalledApp {
    pub name: String,
    pub publisher: String,
    pub version: String,
    /// The app's own install folder, if it could be confirmed.
    pub install_dir: Option<PathBuf>,
    /// Registered location that failed validation (shared or publisher folder).
    pub registered_dir: Option<PathBuf>,
    /// Whether `install_dir` came from InstallLocation (rather than being guessed).
    pub dir_explicit: bool,
    pub uninstall_cmd: Option<String>,
    /// Size the installer recorded, in bytes.
    pub estimated_size: u64,
    pub hive: Hive,
    /// Path of its Uninstall registry key, relative to the hive.
    pub key: String,
    pub is_msi: bool,
}

impl InstalledApp {
    pub fn still_installed(&self) -> bool {
        crate::remove::key_exists(self.hive, &self.key)
    }
}

pub fn list() -> Vec<InstalledApp> {
    let rules = safety::Rules::new();
    let mut apps: Vec<InstalledApp> = Vec::new();
    for (hive, base) in UNINSTALL_KEYS {
        let Ok(root) = hive.key().open_subkey_with_flags(base, KEY_READ) else { continue };
        for sub in root.enum_keys().flatten() {
            let Ok(k) = root.open_subkey_with_flags(&sub, KEY_READ) else { continue };
            if let Some(app) = read_app(&k, hive, &format!(r"{base}\{sub}"), &sub, &rules) {
                apps.push(app);
            }
        }
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps.dedup_by(|a, b| a.name == b.name && a.version == b.version && a.install_dir == b.install_dir);
    validate_dirs(&mut apps);
    apps
}

/// Drops install folders shared with other apps (e.g. a whole Steam library).
pub fn validate_dirs(apps: &mut [InstalledApp]) {
    let dirs: Vec<Option<String>> = apps.iter().map(|a| a.install_dir.as_deref().map(norm)).collect();
    for i in 0..apps.len() {
        let Some(d) = dirs[i].clone() else { continue };
        let a = &apps[i];
        let m = crate::leftovers::Matcher::new(&crate::leftovers::Target {
            name: a.name.clone(),
            publisher: a.publisher.clone(),
            install_dir: None,
            uninstall_key: None,
            registered_dir: None,
            contains_apps: Vec::new(),
        });
        let leaf = Path::new(&d).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let name_ok = m.name_match(&leaf).is_some();
        let shared = dirs
            .iter()
            .enumerate()
            .any(|(j, o)| j != i && o.as_deref().is_some_and(|o| safety::is_same_or_inside(o, &d)));
        let publisher_folder = !name_ok && m.publisher_match(&leaf);
        let keep = name_ok || (a.dir_explicit && !shared && !publisher_folder);
        if !keep {
            let a = &mut apps[i];
            a.registered_dir = a.install_dir.take();
        }
    }
}

fn read_app(k: &RegKey, hive: Hive, key: &str, sub: &str, rules: &safety::Rules) -> Option<InstalledApp> {
    let s = |n: &str| k.get_value::<String, _>(n).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    let d = |n: &str| k.get_value::<u32, _>(n).ok();
    let name = s("DisplayName")?;
    if d("SystemComponent") == Some(1) || s("ParentKeyName").is_some() {
        return None;
    }
    if matches!(s("ReleaseType").as_deref(), Some("Update" | "Hotfix" | "Security Update")) {
        return None;
    }
    let is_msi = d("WindowsInstaller") == Some(1);
    let mut uninstall_cmd = s("UninstallString");
    if is_msi && is_guid(sub) {
        // Uninstall with /X (some entries say /I, which opens "modify" instead).
        uninstall_cmd = Some(format!("MsiExec.exe /X{sub}"));
    } else if let Some(c) = &uninstall_cmd {
        let lc = c.to_lowercase();
        if lc.starts_with("msiexec") {
            uninstall_cmd = Some(c.replacen("/I{", "/X{", 1).replacen("/i{", "/X{", 1).replacen("/I {", "/X {", 1));
        }
    }

    let explicit = s("InstallLocation")
        .map(|p| PathBuf::from(p.trim_matches('"')))
        .filter(|p| p.is_absolute() && rules.check(p).is_ok());
    let dir_explicit = explicit.is_some();
    let publisher = s("Publisher").unwrap_or_default();
    let install_dir = explicit
        .or_else(|| s("DisplayIcon").and_then(|i| dir_from_command(&i, rules, &name, &publisher)))
        .or_else(|| uninstall_cmd.as_deref().and_then(|c| dir_from_command(c, rules, &name, &publisher)));

    Some(InstalledApp {
        name,
        publisher,
        version: s("DisplayVersion").unwrap_or_default(),
        install_dir,
        registered_dir: None,
        dir_explicit,
        uninstall_cmd,
        estimated_size: d("EstimatedSize").unwrap_or(0) as u64 * 1024,
        hive,
        key: key.to_string(),
        is_msi,
    })
}

fn is_guid(s: &str) -> bool {
    s.len() == 38 && s.starts_with('{') && s.ends_with('}')
}

/// Extracts the executable path from a command line or icon reference.
pub fn exe_from_command(cmd: &str) -> Option<PathBuf> {
    let cmd = cmd.trim();
    let path = if let Some(rest) = cmd.strip_prefix('"') {
        rest.split('"').next()?.to_string()
    } else {
        let lc = cmd.to_lowercase();
        match lc.find(".exe") {
            Some(i) => cmd[..i + 4].to_string(),
            None => cmd.split(',').next()?.to_string(),
        }
    };
    let p = PathBuf::from(path.split(',').next()?.trim());
    p.is_absolute().then_some(p)
}

/// Guesses an install folder from an uninstaller or icon path.
fn dir_from_command(cmd: &str, rules: &safety::Rules, name: &str, publisher: &str) -> Option<PathBuf> {
    let exe = exe_from_command(cmd)?;
    let dir = exe.parent()?.to_path_buf();
    let nd = norm(&dir);
    if nd.contains(r"\windows\") || nd.ends_with(r"\windows") || nd.contains(r"\package cache") || nd.contains(r"\installer") {
        return None;
    }
    let m = crate::leftovers::Matcher::new(&crate::leftovers::Target {
        name: name.into(),
        publisher: publisher.into(),
        install_dir: None,
        uninstall_key: None,
        registered_dir: None,
        contains_apps: Vec::new(),
    });
    let k = safety::KnownDirs::get();
    let mut roots: Vec<PathBuf> = k.program_files.clone();
    roots.extend(k.local_programs.clone());
    roots.extend(k.local.clone());
    roots.extend(k.roaming.clone());
    roots.extend(k.program_data.clone());
    // Longest root first, so ...\Local\Programs wins over ...\Local.
    roots.sort_by_key(|r| std::cmp::Reverse(norm(r).len()));
    for r in roots {
        let nr = norm(&r);
        if safety::is_inside(&nd, &nr) {
            let rest = dir.to_string_lossy()[nr.len()..].trim_start_matches('\\').to_string();
            let mut parts = rest.split('\\').filter(|p| !p.is_empty());
            let first = parts.next()?;
            let mut d = r.join(first);
            if m.name_match(first).is_none()
                && let Some(second) = parts.next()
                    && m.name_match(second).is_some() {
                        d = d.join(second);
                    }
            return rules.check(&d).is_ok().then_some(d);
        }
    }
    rules.check(&dir).is_ok().then_some(dir)
}

/// The app whose install folder holds `path`, if any.
pub fn owner_of<'a>(apps: &'a [InstalledApp], path: &Path) -> Option<&'a InstalledApp> {
    let p = norm(path);
    apps.iter()
        .filter(|a| a.install_dir.as_ref().is_some_and(|d| safety::is_same_or_inside(&p, &norm(d))))
        .max_by_key(|a| norm(a.install_dir.as_ref().unwrap()).len())
}

/// Apps installed somewhere inside `path`.
pub fn apps_inside<'a>(apps: &'a [InstalledApp], path: &Path) -> Vec<&'a InstalledApp> {
    let p = norm(path);
    apps.iter()
        .filter(|a| a.install_dir.as_ref().is_some_and(|d| safety::is_inside(&norm(d), &p)))
        .collect()
}

// ---------------------------------------------------------------- running the uninstaller

/// Uninstaller run inside a job object, so relaunched child processes are tracked.
pub struct Uninstaller {
    job: HANDLE,
    process: HANDLE,
    /// Launched through the shell (e.g. a `steam://` link), so it can't be tracked.
    pub untracked: bool,
}

unsafe impl Send for Uninstaller {}

impl Uninstaller {
    pub fn start(cmd: &str) -> Result<Uninstaller, String> {
        let trimmed = cmd.trim();
        if trimmed.contains("://") && !trimmed.to_lowercase().contains(".exe") {
            // A URL such as steam://uninstall/123: hand it to the shell.
            std::process::Command::new("explorer.exe")
                .arg(trimmed)
                .spawn()
                .map_err(|e| format!("could not open {trimmed}: {e}"))?;
            return Ok(Uninstaller { job: std::ptr::null_mut(), process: std::ptr::null_mut(), untracked: true });
        }
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err("could not create a job object".into());
            }
            let mut si: STARTUPINFOW = std::mem::zeroed();
            si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
            let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
            let mut line: Vec<u16> = trimmed.encode_utf16().chain(std::iter::once(0)).collect();
            let ok = CreateProcessW(
                std::ptr::null(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_SUSPENDED,
                std::ptr::null(),
                std::ptr::null(),
                &si,
                &mut pi,
            );
            if ok == 0 {
                let e = std::io::Error::last_os_error();
                CloseHandle(job);
                return Err(format!("could not start the uninstaller ({e}). Command: {trimmed}"));
            }
            AssignProcessToJobObject(job, pi.hProcess);
            ResumeThread(pi.hThread);
            CloseHandle(pi.hThread);
            Ok(Uninstaller { job, process: pi.hProcess, untracked: false })
        }
    }

    /// Whether the uninstaller (or anything it started) is still running.
    pub fn running(&self) -> bool {
        if self.untracked {
            return false;
        }
        unsafe {
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = std::mem::zeroed();
            let ok = QueryInformationJobObject(
                self.job,
                JobObjectBasicAccountingInformation,
                &mut info as *mut _ as *mut _,
                std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            );
            ok != 0 && info.ActiveProcesses > 0
        }
    }
}

impl Drop for Uninstaller {
    fn drop(&mut self) {
        unsafe {
            if !self.process.is_null() {
                CloseHandle(self.process);
            }
            if !self.job.is_null() {
                CloseHandle(self.job);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exe_parsing() {
        assert_eq!(
            exe_from_command(r#""C:\Program Files\App\unins000.exe" /SILENT"#),
            Some(PathBuf::from(r"C:\Program Files\App\unins000.exe"))
        );
        assert_eq!(
            exe_from_command(r"C:\Program Files\App\uninstall.exe /S"),
            Some(PathBuf::from(r"C:\Program Files\App\uninstall.exe"))
        );
        assert_eq!(exe_from_command(r"C:\Program Files\App\app.ico,0"), Some(PathBuf::from(r"C:\Program Files\App\app.ico")));
        assert_eq!(exe_from_command("MsiExec.exe /X{123}"), None);
    }

    #[test]
    fn lists_apps() {
        let apps = list();
        assert!(!apps.is_empty());
    }

    #[test]
    fn tracks_child_processes() {
        // cmd starts a child (ping, ~1s) and exits at once; the job must still count the child.
        let u = Uninstaller::start(r#"cmd.exe /c start "" /b ping -n 2 127.0.0.1"#).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(u.running());
        let t = std::time::Instant::now();
        while u.running() && t.elapsed().as_secs() < 10 {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(!u.running());
    }
}
