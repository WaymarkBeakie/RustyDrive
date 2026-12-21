//! Listing drives and their free space.

use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW,
};

#[derive(Clone, Debug)]
pub struct DriveInfo {
    /// e.g. `C:\`
    pub root: String,
    pub label: String,
    pub filesystem: String,
    pub total: u64,
    pub free: u64,
    pub kind: &'static str,
}

impl DriveInfo {
    pub fn title(&self) -> String {
        let label = if self.label.is_empty() { self.kind } else { &self.label };
        let fs = if self.filesystem.is_empty() { String::new() } else { format!(", {}", self.filesystem) };
        format!("{} {label}{fs}", self.root.trim_end_matches('\\'))
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

pub fn list() -> Vec<DriveInfo> {
    let mut buf = [0u16; 512];
    let len = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) } as usize;
    if len == 0 || len > buf.len() {
        return Vec::new();
    }
    buf[..len]
        .split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .filter_map(|s| {
            let root = String::from_utf16_lossy(s);
            let w = wide(&root);
            let kind = match unsafe { GetDriveTypeW(w.as_ptr()) } {
                2 => "Removable drive",
                3 => "Local disk",
                4 => "Network drive",
                5 => "CD/DVD drive",
                6 => "RAM disk",
                _ => return None,
            };
            let (label, filesystem) = volume_info(&root).unwrap_or_default();
            let (total, free) = space(&root).unwrap_or((0, 0));
            if total == 0 && kind != "Local disk" {
                return None; // empty card reader / optical drive
            }
            Some(DriveInfo { root, label, filesystem, total, free, kind })
        })
        .collect()
}

fn volume_info(root: &str) -> Option<(String, String)> {
    let w = wide(root);
    let mut name = [0u16; 261];
    let mut fs = [0u16; 261];
    let ok = unsafe {
        GetVolumeInformationW(
            w.as_ptr(),
            name.as_mut_ptr(),
            name.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs.as_mut_ptr(),
            fs.len() as u32,
        )
    };
    (ok != 0).then(|| (from_wide(&name), from_wide(&fs)))
}

/// File system name of a volume root such as `C:\`, e.g. `NTFS`.
pub fn filesystem(root: &str) -> Option<String> {
    volume_info(root).map(|(_, fs)| fs)
}

/// (total bytes, free bytes) of the volume holding `root`.
pub fn space(root: &str) -> Option<(u64, u64)> {
    let w = wide(root);
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) };
    (ok != 0).then_some((total, free))
}
