//! Read-only: lists installed apps, then shows what the leftover finder would offer for one.
//!   cargo run --release --example leftovers_dry_run -- "app name substring"
use rustydrive::{apps, format_size, leftovers};

fn main() {
    let query = std::env::args().nth(1).unwrap_or_default().to_lowercase();
    let list = apps::list();
    println!("{} installed apps", list.len());
    let Some(app) = list.iter().find(|a| a.name.to_lowercase().contains(&query)) else {
        for a in list.iter().take(400) {
            println!("  {}  |  {}  |  {:?}  | registered {:?}", a.name, a.publisher, a.install_dir, a.registered_dir);
        }
        return;
    };
    println!("app: {} | {} | dir {:?}\n  uninstall: {:?}\n  key: {:?} {}", app.name, app.publisher, app.install_dir, app.uninstall_cmd, app.hive, app.key);
    let t = std::time::Instant::now();
    let found = leftovers::find(&leftovers::Target::from_app(app, &list), &|_| {});
    println!("{} candidates in {:.2?}:", found.len(), t.elapsed());
    for l in found {
        println!("  [{:?}] {:<22} {:>9}  {}   ({})", l.confidence, l.category.label(), if l.size > 0 { format_size(l.size) } else { String::new() }, l.display(), l.reason);
    }
}
