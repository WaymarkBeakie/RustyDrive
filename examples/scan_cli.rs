//! Headless scan, for testing the scanners without the GUI.
//!
//!   cargo run --release --example scan_cli -- C:\            (MFT; needs an elevated shell)
//!   cargo run --release --example scan_cli -- --walk D:\Games (directory walk)

use disk_sweep::scan::{self, Progress};
use disk_sweep::tree::{Metric, ROOT};
use disk_sweep::{format_count, format_size};
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let walk = args.iter().any(|a| a == "--walk");
    let target = args.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_else(|| "C:\\".into());

    let progress = Progress::default();
    let result = if walk {
        scan::scan_folder(&PathBuf::from(&target), &progress)
    } else {
        scan::scan_volume(&target, &progress)
    };
    let result = match result {
        Ok(r) => r,
        Err(e) => {
            eprintln!("scan failed: {e}");
            std::process::exit(1);
        }
    };
    let t = &result.tree;
    if let Some(r) = &result.fallback_reason {
        println!("note: {r}");
    }
    let root = t.node(ROOT);
    println!(
        "{} via {:?} in {:.2?}: {} files, {} folders, {} on disk ({} logical), {} unreadable folders",
        t.root_path.display(),
        t.source,
        t.scan_time,
        format_count(root.files),
        format_count(root.dirs),
        format_size(root.alloc),
        format_size(root.size),
        t.unreadable,
    );
    if let Some((total, free)) = disk_sweep::drives::space(&target) {
        println!("volume: {} used of {}", format_size(total - free), format_size(total));
    }
    println!("\nlargest top-level items:");
    for &c in t.children(ROOT).iter().take(12) {
        println!("  {:>10}  {}", format_size(t.value(c, Metric::Allocated)), t.name(c));
    }
    println!("\nlargest files:");
    for i in t.largest_files(ROOT, 10, Metric::Allocated) {
        println!("  {:>10}  {}", format_size(t.value(i, Metric::Allocated)), t.path(i).display());
    }
}
