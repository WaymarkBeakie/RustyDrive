//! NTFS scanner that reads the Master File Table directly (needs admin).

use crate::scan::Progress;
use crate::tree::{FlatEntry, NONE};
use rayon::prelude::*;
use std::fs::{File, OpenOptions};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::sync::atomic::Ordering;

const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_WRITE: u32 = 2;

const ATTR_STANDARD_INFO: u32 = 0x10;
const ATTR_FILE_NAME: u32 = 0x30;
const ATTR_DATA: u32 = 0x80;
const ATTR_END: u32 = 0xFFFF_FFFF;

const REF_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
const ROOT_RECORD: u64 = 5;
/// `$BadClus` has a sparse stream as large as the whole volume; it holds no real data.
const BADCLUS_RECORD: u64 = 8;

const CHUNK_BYTES: u64 = 8 * 1024 * 1024;

struct Volume {
    file: File,
    cluster: u64,
    record_size: u64,
    mft_lcn: u64,
}

/// A contiguous piece of `$MFT`: `len` bytes at volume offset `disk_off` (None = sparse).
struct Run {
    mft_off: u64,
    disk_off: Option<u64>,
    len: u64,
}

/// What one MFT record contributes.
struct Parsed {
    record: u64,
    /// Set for extension records, which belong to another (base) record.
    base: Option<u64>,
    is_dir: bool,
    name: Option<String>,
    name_score: u8,
    parent: u64,
    size: u64,
    alloc: u64,
    modified: u32,
}

#[derive(Default)]
struct Slot {
    used: bool,
    is_dir: bool,
    name: Option<String>,
    name_score: u8,
    parent: u64,
    size: u64,
    alloc: u64,
    modified: u32,
}

/// Reads every record of the volume at `root` (e.g. `C:\`) into flat entries; entry 0 is the root.
pub fn scan(root: &str, progress: &Progress) -> Result<Vec<FlatEntry>, String> {
    let vol = open(root)?;
    let runs = mft_runs(&vol)?;
    let mft_size: u64 = runs.last().map(|r| r.mft_off + r.len).unwrap_or(0);
    let records = mft_size / vol.record_size;
    progress.total.store(records, Ordering::Relaxed);

    let parsed = read_records(&vol, &runs, records, progress)?;
    progress.set_phase("Linking folders");
    Ok(link(parsed, records))
}

fn open(root: &str) -> Result<Volume, String> {
    let device = format!(r"\\.\{}", root.trim_end_matches('\\'));
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&device)
        .map_err(|e| match e.raw_os_error() {
            Some(5) => "access denied (run as administrator)".to_string(),
            _ => format!("cannot open {device}: {e}"),
        })?;

    let mut boot = [0u8; 512];
    read_at(&file, &mut boot, 0)?;
    if &boot[3..11] != b"NTFS    " {
        return Err("not an NTFS boot sector".into());
    }
    let sector = u16le(&boot, 0x0B) as u64;
    let cluster = sector * boot[0x0D] as u64;
    let raw = boot[0x40] as i8;
    let record_size = if raw > 0 { raw as u64 * cluster } else { 1u64 << (-(raw as i32)) };
    if cluster == 0 || !(512..=65536).contains(&record_size) {
        return Err("unexpected NTFS geometry".into());
    }
    let mft_lcn = u64le(&boot, 0x30);
    Ok(Volume { file, cluster, record_size, mft_lcn })
}

/// Where `$MFT` itself lives on disk, from the `$DATA` attribute of record 0.
fn mft_runs(vol: &Volume) -> Result<Vec<Run>, String> {
    let lcn = vol.mft_lcn;
    let mut rec = vec![0u8; vol.record_size as usize];
    read_at(&vol.file, &mut rec, lcn * vol.cluster)?;
    if &rec[0..4] != b"FILE" {
        return Err("MFT record 0 is not a FILE record".into());
    }
    apply_fixup(&mut rec).ok_or("MFT record 0 failed its integrity check")?;

    let mut found = None;
    for_each_attr(&rec, |ty, a| {
        if ty == ATTR_DATA && a[8] != 0 && a[9] == 0 && u64le(a, 0x10) == 0 {
            found = Some((u64le(a, 0x30), parse_runlist(a, u16le(a, 0x20) as usize)));
        }
    });
    let (data_size, raw_runs) = found.ok_or("MFT has no data runs")?;

    let mut runs = Vec::new();
    let mut mft_off = 0u64;
    for (lcn, clusters) in raw_runs {
        if mft_off >= data_size {
            break;
        }
        let len = (clusters * vol.cluster).min(data_size - mft_off);
        runs.push(Run { mft_off, disk_off: lcn.map(|l| l * vol.cluster), len });
        mft_off += len;
    }
    if mft_off < data_size {
        // The rest of the run list sits in an extension record via $ATTRIBUTE_LIST;
        // extremely fragmented MFTs are rare enough to hand to the directory walk.
        return Err("MFT is too fragmented to read directly".into());
    }
    Ok(runs)
}

fn read_records(
    vol: &Volume,
    runs: &[Run],
    records: u64,
    progress: &Progress,
) -> Result<Vec<Parsed>, String> {
    let rs = vol.record_size;
    let chunk = (CHUNK_BYTES / rs).max(1) * rs;
    let total_bytes = records * rs;
    let mut buf = vec![0u8; chunk as usize];
    let mut parsed = Vec::with_capacity(records as usize);
    let mut off = 0u64;

    while off < total_bytes {
        if progress.cancelled() {
            return Err("Scan cancelled".into());
        }
        let len = chunk.min(total_bytes - off);
        let b = &mut buf[..len as usize];
        read_mft_range(vol, runs, off, b)?;
        let first = off / rs;
        let part: Vec<Parsed> = b
            .par_chunks_mut(rs as usize)
            .enumerate()
            .filter_map(|(i, r)| parse_record(r, first + i as u64))
            .collect();
        parsed.extend(part);
        off += len;
        progress.done.store(off / rs, Ordering::Relaxed);
    }
    Ok(parsed)
}

/// Fills `buf` with `$MFT` bytes starting at logical offset `off`, which may span runs.
fn read_mft_range(vol: &Volume, runs: &[Run], off: u64, buf: &mut [u8]) -> Result<(), String> {
    let end = off + buf.len() as u64;
    for run in runs {
        let (rs, re) = (run.mft_off, run.mft_off + run.len);
        if re <= off || rs >= end {
            continue;
        }
        let s = rs.max(off);
        let e = re.min(end);
        let dst = &mut buf[(s - off) as usize..(e - off) as usize];
        match run.disk_off {
            Some(d) => read_at(&vol.file, dst, d + (s - rs))?,
            None => dst.fill(0),
        }
    }
    Ok(())
}

fn parse_record(r: &mut [u8], record: u64) -> Option<Parsed> {
    if &r[0..4] != b"FILE" {
        return None;
    }
    let flags = u16le(r, 0x16);
    if flags & 1 == 0 {
        return None; // not in use
    }
    apply_fixup(r)?;
    let base = u64le(r, 0x20) & REF_MASK;
    let mut p = Parsed {
        record,
        base: (base != 0).then_some(base),
        is_dir: flags & 2 != 0,
        name: None,
        name_score: 0,
        parent: NONE as u64,
        size: 0,
        alloc: 0,
        modified: 0,
    };

    for_each_attr(r, |ty, a| match ty {
        ATTR_STANDARD_INFO if a[8] == 0 => {
            if let Some(v) = resident_value(a) {
                p.modified = filetime_to_unix(u64le(v, 0x08));
            }
        }
        ATTR_FILE_NAME if a[8] == 0 => {
            let Some(v) = resident_value(a) else { return };
            if v.len() < 0x42 {
                return;
            }
            let len = v[0x40] as usize;
            // Prefer the long (Win32) name over the 8.3 DOS alias.
            let score = match v[0x41] {
                1 | 3 => 3,
                0 => 2,
                _ => 1,
            };
            if score <= p.name_score || v.len() < 0x42 + len * 2 {
                return;
            }
            let units: Vec<u16> = v[0x42..0x42 + len * 2]
                .as_chunks::<2>().0.iter()
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            p.name = Some(String::from_utf16_lossy(&units));
            p.name_score = score;
            p.parent = u64le(v, 0) & REF_MASK;
        }
        ATTR_DATA if record != BADCLUS_RECORD => {
            if a[8] == 0 {
                p.size += u32le(a, 0x10) as u64;
            } else if u64le(a, 0x10) == 0 && a.len() >= 0x40 {
                // Sizes are only valid in the piece of the stream that starts at VCN 0.
                let alloc = u64le(a, 0x28);
                p.size += u64le(a, 0x30);
                let compressed_or_sparse = u16le(a, 0x0C) & 0x8001 != 0;
                p.alloc += if compressed_or_sparse && a.len() >= 0x48 && u16le(a, 0x20) >= 0x48 {
                    u64le(a, 0x40)
                } else {
                    alloc
                };
            }
        }
        _ => {}
    });
    Some(p)
}

/// Merges extension records into their base records and turns records into tree entries.
fn link(parsed: Vec<Parsed>, records: u64) -> Vec<FlatEntry> {
    let mut slots: Vec<Slot> = (0..records).map(|_| Slot::default()).collect();
    let mut extensions = Vec::new();
    for p in parsed {
        if p.record >= records {
            continue;
        }
        if p.base.is_some() {
            extensions.push(p);
            continue;
        }
        let s = &mut slots[p.record as usize];
        *s = Slot {
            used: true,
            is_dir: p.is_dir,
            name: p.name,
            name_score: p.name_score,
            parent: p.parent,
            size: p.size,
            alloc: p.alloc,
            modified: p.modified,
        };
    }
    for p in extensions {
        let b = p.base.unwrap();
        let Some(s) = slots.get_mut(b as usize).filter(|s| s.used) else { continue };
        s.size += p.size;
        s.alloc += p.alloc;
        if p.name_score > s.name_score {
            s.name = p.name;
            s.name_score = p.name_score;
            s.parent = p.parent;
        }
    }

    let root = ROOT_RECORD as usize;
    let mut index = vec![NONE; records as usize];
    let mut entries = Vec::with_capacity(records as usize);
    entries.push(FlatEntry {
        parent: NONE,
        name: String::new(),
        is_dir: true,
        size: slots.get(root).map(|s| s.size).unwrap_or(0),
        alloc: slots.get(root).map(|s| s.alloc).unwrap_or(0),
        modified: 0,
    });
    if root < index.len() {
        index[root] = 0;
    }
    for (rec, s) in slots.iter().enumerate() {
        if rec == root || !s.used || s.name.is_none() {
            continue;
        }
        index[rec] = entries.len() as u32;
        entries.push(FlatEntry {
            parent: NONE,
            name: String::new(),
            is_dir: s.is_dir,
            size: s.size,
            alloc: s.alloc,
            modified: s.modified,
        });
    }
    for (rec, s) in slots.into_iter().enumerate() {
        let i = index[rec];
        if i == NONE || i == 0 {
            continue;
        }
        let e = &mut entries[i as usize];
        e.name = s.name.unwrap_or_default();
        // Orphans (parent record gone) hang off the root; Tree::build re-checks the rest.
        e.parent = index.get(s.parent as usize).copied().filter(|&p| p != NONE).unwrap_or(0);
    }
    entries
}

/// Restores the bytes NTFS swaps out at the end of each 512-byte sector.
fn apply_fixup(r: &mut [u8]) -> Option<()> {
    let usa_off = u16le(r, 4) as usize;
    let usa_count = u16le(r, 6) as usize;
    if usa_count < 2 || usa_off + usa_count * 2 > r.len() {
        return None;
    }
    let stride = r.len() / (usa_count - 1);
    let check = [r[usa_off], r[usa_off + 1]];
    for i in 1..usa_count {
        let end = i * stride;
        if end > r.len() || end < 2 {
            return None;
        }
        if r[end - 2..end] != check {
            return None; // torn write
        }
        r[end - 2] = r[usa_off + i * 2];
        r[end - 1] = r[usa_off + i * 2 + 1];
    }
    Some(())
}

fn for_each_attr(r: &[u8], mut f: impl FnMut(u32, &[u8])) {
    let used = (u32le(r, 0x18) as usize).min(r.len());
    let mut off = u16le(r, 0x14) as usize;
    while off + 16 <= used {
        let ty = u32le(r, off);
        if ty == ATTR_END {
            break;
        }
        let len = u32le(r, off + 4) as usize;
        if len < 16 || off + len > used {
            break;
        }
        f(ty, &r[off..off + len]);
        off += len;
    }
}

fn resident_value(a: &[u8]) -> Option<&[u8]> {
    if a.len() < 0x18 {
        return None;
    }
    let len = u32le(a, 0x10) as usize;
    let off = u16le(a, 0x14) as usize;
    a.get(off..off + len)
}

/// Decodes a run list into (starting cluster or None for sparse, length in clusters).
fn parse_runlist(a: &[u8], mut pos: usize) -> Vec<(Option<u64>, u64)> {
    let mut runs = Vec::new();
    let mut lcn: i64 = 0;
    while pos < a.len() {
        let header = a[pos];
        if header == 0 {
            break;
        }
        let len_bytes = (header & 0x0F) as usize;
        let off_bytes = (header >> 4) as usize;
        pos += 1;
        if len_bytes == 0 || len_bytes > 8 || off_bytes > 8 || pos + len_bytes + off_bytes > a.len() {
            break;
        }
        let mut len = 0u64;
        for i in 0..len_bytes {
            len |= (a[pos + i] as u64) << (8 * i);
        }
        pos += len_bytes;
        if off_bytes == 0 {
            runs.push((None, len));
        } else {
            let mut delta: i64 = 0;
            for i in 0..off_bytes {
                delta |= (a[pos + i] as i64) << (8 * i);
            }
            let shift = 64 - 8 * off_bytes as u32;
            delta = (delta << shift) >> shift; // sign-extend
            lcn += delta;
            runs.push((Some(lcn as u64), len));
        }
        pos += off_bytes;
    }
    runs
}

fn read_at(f: &File, buf: &mut [u8], mut off: u64) -> Result<(), String> {
    let mut done = 0;
    while done < buf.len() {
        match f.seek_read(&mut buf[done..], off) {
            Ok(0) => return Err("unexpected end of volume".into()),
            Ok(n) => {
                done += n;
                off += n as u64;
            }
            Err(e) => return Err(format!("read failed at offset {off}: {e}")),
        }
    }
    Ok(())
}

/// Windows FILETIME (100 ns ticks since 1601) to Unix seconds.
fn filetime_to_unix(ft: u64) -> u32 {
    (ft / 10_000_000).saturating_sub(11_644_473_600).min(u32::MAX as u64) as u32
}

fn u16le(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]])).unwrap_or(0)
}

fn u32le(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}

fn u64le(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap())).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runlist_decoding() {
        // 0x21: 1 length byte, 2 offset bytes. Run 1: 0x18 clusters at 0x5634.
        // Run 2: 0x10 clusters at -0x10 relative (0xFFF0 sign-extended).
        let a = [0x21, 0x18, 0x34, 0x56, 0x21, 0x10, 0xF0, 0xFF, 0x01, 0x05, 0x00];
        let runs = parse_runlist(&a, 0);
        assert_eq!(runs, vec![(Some(0x5634), 0x18), (Some(0x5624), 0x10), (None, 5)]);
    }

    #[test]
    fn fixup_restores_bytes() {
        let mut r = vec![0u8; 1024];
        r[4] = 0x30; // usa at 0x30
        r[6] = 3; // check value + 2 entries
        r[0x30] = 0xAB;
        r[0x31] = 0xCD;
        r[0x32] = 1;
        r[0x33] = 2;
        r[0x34] = 3;
        r[0x35] = 4;
        r[510] = 0xAB;
        r[511] = 0xCD;
        r[1022] = 0xAB;
        r[1023] = 0xCD;
        assert!(apply_fixup(&mut r).is_some());
        assert_eq!(&r[510..512], &[1, 2]);
        assert_eq!(&r[1022..1024], &[3, 4]);
        r[510] = 0;
        r[1022] = 0xAB;
        r[1023] = 0xCD;
        assert!(apply_fixup(&mut r).is_none());
    }
}
