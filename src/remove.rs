//! Low-level removal: files, registry, services, tasks, firewall rules.

use std::fs;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_WANTNUKEWARNING, SHEmptyRecycleBinW, SHERB_NOCONFIRMATION,
    SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHFILEOPSTRUCTW, SHFileOperationW, SHQUERYRBINFO, SHQueryRecycleBinW,
};
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE};

fn wide_os(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

// ---------------------------------------------------------------- files

/// Moves paths to the Recycle Bin.
pub fn recycle(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    // Double-NUL-terminated list of paths.
    let mut from: Vec<u16> = Vec::new();
    for p in paths {
        from.extend(p.as_os_str().encode_wide());
        from.push(0);
    }
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    let rc = unsafe { SHFileOperationW(&mut op) };
    if op.fAnyOperationsAborted != 0 {
        return Err("cancelled".into());
    }
    if rc != 0 {
        return Err(match rc {
            0x20 => "a file is in use by another program".into(),
            0x5 | 0x78 => "access denied".into(),
            0x2 | 0x3 | 0x7C => "not found".into(),
            _ => format!("Windows reported error 0x{rc:X}"),
        });
    }
    Ok(())
}

#[derive(Default, Debug)]
pub struct DeleteStats {
    pub removed: u64,
    pub failed: Vec<(PathBuf, String)>,
}

/// Deletes a file or folder tree without following links; keeps going past failures.
pub fn delete_permanently(path: &Path, stats: &mut DeleteStats) {
    let md = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                stats.failed.push((path.to_path_buf(), e.to_string()));
            }
            return;
        }
    };
    let ft = md.file_type();
    if md.permissions().readonly() {
        let mut perm = md.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        let _ = fs::set_permissions(path, perm);
    }
    if ft.is_dir() && !ft.is_symlink() {
        if let Ok(rd) = fs::read_dir(path) {
            for e in rd.flatten() {
                delete_permanently(&e.path(), stats);
            }
        }
        match fs::remove_dir(path) {
            Ok(()) => stats.removed += 1,
            Err(e) => stats.failed.push((path.to_path_buf(), short_err(&e))),
        }
    } else {
        let r = if ft.is_symlink() && fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false) {
            fs::remove_dir(path)
        } else {
            fs::remove_file(path).or_else(|_| fs::remove_dir(path))
        };
        match r {
            Ok(()) => stats.removed += 1,
            Err(e) => stats.failed.push((path.to_path_buf(), short_err(&e))),
        }
    }
}

fn short_err(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(32) | Some(33) => "in use by another program".into(),
        Some(5) => "access denied".into(),
        Some(145) => "folder not empty (something inside could not be removed)".into(),
        _ => e.to_string(),
    }
}

/// Schedules `path` for deletion at the next restart (for locked files).
pub fn delete_at_reboot(path: &Path) -> Result<u64, String> {
    let mut count = 0;
    let md = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if md.is_dir() && !md.file_type().is_symlink()
        && let Ok(rd) = fs::read_dir(path) {
            for e in rd.flatten() {
                count += delete_at_reboot(&e.path())?;
            }
        }
    let w = wide_os(path.as_os_str());
    if unsafe { MoveFileExW(w.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT) } == 0 {
        return Err(format!("could not schedule {}: {}", path.display(), std::io::Error::last_os_error()));
    }
    Ok(count + 1)
}

/// Bytes and item count currently in all Recycle Bins.
pub fn recycle_bin_size() -> Option<(u64, u64)> {
    let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, i64Size: 0, i64NumItems: 0 };
    let hr = unsafe { SHQueryRecycleBinW(std::ptr::null(), &mut info) };
    (hr >= 0).then_some((info.i64Size as u64, info.i64NumItems as u64))
}

/// Permanently empties every Recycle Bin. The caller must have confirmed this with the user.
pub fn empty_recycle_bin() -> Result<(), String> {
    let hr = unsafe {
        SHEmptyRecycleBinW(std::ptr::null_mut(), std::ptr::null(), SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND)
    };
    // E_UNEXPECTED is returned when the bin is already empty.
    if hr >= 0 || hr as u32 == 0x8000_FFFF { Ok(()) } else { Err(format!("Windows reported error 0x{:X}", hr as u32)) }
}

// ---------------------------------------------------------------- registry

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Hive {
    CurrentUser,
    LocalMachine,
}

impl Hive {
    pub fn key(self) -> RegKey {
        RegKey::predef(match self {
            Hive::CurrentUser => HKEY_CURRENT_USER,
            Hive::LocalMachine => HKEY_LOCAL_MACHINE,
        })
    }
    pub fn short(self) -> &'static str {
        match self {
            Hive::CurrentUser => "HKCU",
            Hive::LocalMachine => "HKLM",
        }
    }
    pub fn long(self) -> &'static str {
        match self {
            Hive::CurrentUser => "HKEY_CURRENT_USER",
            Hive::LocalMachine => "HKEY_LOCAL_MACHINE",
        }
    }
}

pub fn key_exists(hive: Hive, path: &str) -> bool {
    hive.key().open_subkey_with_flags(path, KEY_READ).is_ok()
}

fn run_quiet(exe: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(exe)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("could not run {exe}: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    if out.status.success() { Ok(text) } else { Err(text.trim().lines().last().unwrap_or("failed").to_string()) }
}

/// Saves a whole key (and everything under it) with `reg export`.
pub fn backup_key(hive: Hive, path: &str, file: &Path) -> Result<(), String> {
    let full = format!(r"{}\{}", hive.short(), path);
    run_quiet("reg.exe", &["export", &full, &file.to_string_lossy(), "/y"]).map(|_| ())
}

/// Writes a `.reg` file that restores one string value.
pub fn backup_value(hive: Hive, key: &str, name: &str, file: &Path) -> Result<(), String> {
    let k = hive.key().open_subkey_with_flags(key, KEY_READ).map_err(|e| e.to_string())?;
    let data: String = k.get_value(name).map_err(|e| format!("value is not text ({e})"))?;
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let body = format!(
        "Windows Registry Editor Version 5.00\r\n\r\n[{}\\{}]\r\n\"{}\"=\"{}\"\r\n",
        hive.long(),
        key,
        esc(name),
        esc(&data)
    );
    let mut f = fs::File::create(file).map_err(|e| e.to_string())?;
    // .reg files are UTF-16LE with a BOM.
    let mut bytes = vec![0xFF, 0xFE];
    for u in body.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    f.write_all(&bytes).map_err(|e| e.to_string())
}

pub fn delete_key(hive: Hive, path: &str) -> Result<(), String> {
    if path.matches('\\').count() < 1 {
        return Err("refusing to delete a top-level registry key".into());
    }
    hive.key().delete_subkey_all(path).map_err(|e| e.to_string())
}

pub fn delete_value(hive: Hive, key: &str, name: &str) -> Result<(), String> {
    let k = hive.key().open_subkey_with_flags(key, KEY_SET_VALUE).map_err(|e| e.to_string())?;
    k.delete_value(name).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- services, tasks, firewall

pub fn delete_service(name: &str) -> Result<(), String> {
    let _ = run_quiet("sc.exe", &["stop", name]);
    // Give it a moment to stop so its files are released.
    for _ in 0..20 {
        match run_quiet("sc.exe", &["query", name]) {
            Ok(s) if s.contains("STOPPED") => break,
            Err(_) => break,
            _ => std::thread::sleep(std::time::Duration::from_millis(250)),
        }
    }
    run_quiet("sc.exe", &["delete", name]).map(|_| ())
}

pub fn backup_task(name: &str, file: &Path) -> Result<(), String> {
    let xml = run_quiet("schtasks.exe", &["/Query", "/TN", name, "/XML"])?;
    fs::write(file, xml).map_err(|e| e.to_string())
}

pub fn delete_task(name: &str) -> Result<(), String> {
    run_quiet("schtasks.exe", &["/Delete", "/TN", name, "/F"]).map(|_| ())
}

pub const FIREWALL_KEY: &str = r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\FirewallRules";

pub fn delete_firewall_rule(id: &str) -> Result<(), String> {
    // Through PowerShell so the firewall service applies it immediately.
    let cmd = format!("Remove-NetFirewallRule -Name '{}' -ErrorAction Stop", id.replace('\'', "''"));
    match run_quiet("powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", &cmd]) {
        Ok(_) => Ok(()),
        // Fall back to removing the stored rule directly.
        Err(_) => delete_value(Hive::LocalMachine, FIREWALL_KEY, id),
    }
}

/// `%LOCALAPPDATA%\RustyDrive\Backups\<timestamp> <label>`
pub fn backup_dir(label: &str) -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let safe: String = label
        .chars()
        .map(|c| if c.is_alphanumeric() || " -_.".contains(c) { c } else { '_' })
        .take(60)
        .collect();
    let dir = base.join("RustyDrive").join("Backups").join(format!("{} {}", timestamp(), safe.trim()));
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn timestamp() -> String {
    let mut t = windows_sys::Win32::Foundation::SYSTEMTIME {
        wYear: 0, wMonth: 0, wDayOfWeek: 0, wDay: 0, wHour: 0, wMinute: 0, wSecond: 0, wMilliseconds: 0,
    };
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
    format!("{:04}-{:02}-{:02} {:02}.{:02}.{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permanent_delete_handles_readonly_and_nesting() {
        let root = std::env::temp_dir().join(format!("rustydrive_test_{}", std::process::id()));
        let deep = root.join("a").join("b");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("x.txt"), b"hello").unwrap();
        let ro = root.join("ro.bin");
        fs::write(&ro, b"data").unwrap();
        let mut p = fs::metadata(&ro).unwrap().permissions();
        p.set_readonly(true);
        fs::set_permissions(&ro, p).unwrap();

        let mut stats = DeleteStats::default();
        delete_permanently(&root, &mut stats);
        assert!(stats.failed.is_empty(), "{:?}", stats.failed);
        assert!(!root.exists());
        assert_eq!(stats.removed, 5);
    }

    #[test]
    #[ignore = "puts a small file in the real Recycle Bin"]
    fn recycle_moves_file() {
        let f = std::env::temp_dir().join(format!("rustydrive_recycle_{}.txt", std::process::id()));
        fs::write(&f, b"to the bin").unwrap();
        recycle(std::slice::from_ref(&f)).unwrap();
        assert!(!f.exists());
    }
}
