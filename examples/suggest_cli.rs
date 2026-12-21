//! Read-only: scans a folder or drive and prints cleanup suggestions and/or duplicates.
//!
//!   cargo run --release --example suggest_cli -- D:\ [--all] [--dupes [--plan]] [--no-suggest]

use rustydrive::dupes::{self, Options};
use rustydrive::safety::Rules;
use rustydrive::suggest::{self, Risk};
use rustydrive::tree::{Metric, ROOT};
use rustydrive::{format_size, scan};
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = PathBuf::from(args.iter().find(|a| !a.starts_with("--")).cloned().unwrap_or_else(|| "C:\\".into()));
    let prog = scan::Progress::default();
    let mut r = if root.parent().is_none() {
        scan::scan_volume(&root.to_string_lossy(), &prog)
    } else {
        scan::scan_folder(&root, &prog)
    }
    .unwrap();
    r.tree.sort_children(Metric::Allocated);
    println!("scanned {} in {:.1?}", root.display(), r.tree.scan_time);

    if !args.iter().any(|a| a == "--no-suggest") {
        let t = std::time::Instant::now();
        let show = if args.iter().any(|a| a == "--all") { usize::MAX } else { 6 };
        let list = suggest::suggest(&r.tree, Metric::Allocated, &Rules::new());
        println!("\n=== {} suggestions in {:.0?}", list.len(), t.elapsed());
        for s in &list {
            let on: u64 = s.items.iter().filter(|i| i.default_on).map(|i| i.size).sum();
            println!("\n[{:?}] {}  —  {} ({} items, {} ticked by default)", s.risk, s.title, format_size(s.size()), s.items.len(), format_size(on));
            if s.risk == Risk::Info {
                continue;
            }
            for i in s.items.iter().take(show) {
                println!("    {:>10}  {}  {}{}", format_size(i.size), i.path.display(), i.note, if i.default_on { "" } else { "  (unticked)" });
            }
            if s.items.len() > show {
                println!("    … {} more", s.items.len() - show);
            }
        }
    }

    if args.iter().any(|a| a == "--dupes") {
        let p = dupes::Progress::default();
        let res = dupes::find(&r.tree, ROOT, &Options::default(), &p).unwrap();
        println!(
            "\n=== duplicates: {} groups, {} wasted | hashed {} files / {} in {:.1?}, {} skipped",
            res.groups.len(),
            format_size(dupes::total_wasted(&res.groups)),
            res.hashed_files,
            format_size(res.hashed_bytes),
            res.elapsed,
            res.skipped
        );
        for g in res.groups.iter().take(15) {
            println!(
                "\n  {} {} × {}  (wasted {}){}",
                if g.is_folder { "FOLDER" } else { "file" },
                g.members.len(),
                format_size(g.size),
                format_size(g.wasted()),
                if g.is_folder { format!(", {} files each", g.files) } else { String::new() }
            );
            for m in &g.members {
                println!("      {}", m.path.display());
            }
        }
        // What the one-click "Remove extra copies" would do.
        if args.iter().any(|a| a == "--plan") {
            let mut plan: Vec<_> = res.groups.iter().filter(|g| dupes::auto_safe(g) && g.members.iter().any(|m| m.protected.is_none())).collect();
            plan.sort_by_key(|g| std::cmp::Reverse(g.size));
            println!("\n=== smart plan (largest 40)");
            for g in plan.iter().take(40) {
                let k = dupes::keeper(g, dupes::Keep::Smart);
                println!("\n  {} × {}  keep because {}", g.members.len(), format_size(g.size), dupes::keep_reason(g, k));
                for (i, m) in g.members.iter().enumerate() {
                    let tag = if i == k { "KEEP  " } else if m.protected.is_some() { "leave " } else { "REMOVE" };
                    println!("      {tag} {}", m.path.display());
                }
            }
        }
        // Spot-check: re-verify the top groups byte-for-byte.
        for g in res.groups.iter().take(5) {
            let ok = dupes::verify_identical(&g.members[0].path, &g.members[1].path);
            println!("  byte-compare {} vs {}: {:?}", g.members[0].path.display(), g.members[1].path.display(), ok);
        }
    }
}
