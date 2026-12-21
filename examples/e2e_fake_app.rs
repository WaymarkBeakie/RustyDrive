//! Installs a fake app ("RustyDriveTestApp"), runs its partial uninstaller, then checks that
//! the leftover finder removes everything else.
//!
//!   cargo run --release --example e2e_fake_app

use rustydrive::apps::{self, Uninstaller};
use rustydrive::leftovers::{self, Confidence, Item, Target};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

const NAME: &str = "RustyDriveTestApp";
const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\RustyDriveTestApp";
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

fn env(v: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(v).unwrap())
}

fn quiet(exe: &str, args: &[&str]) -> bool {
    Command::new(exe).args(args).output().map(|o| o.status.success()).unwrap_or(false)
}

fn main() {
    let admin = quiet("net.exe", &["session"]);
    println!("running {}elevated", if admin { "" } else { "NOT " });

    // ------------------------------------------------------------ install
    let dir = env("LOCALAPPDATA").join("Programs").join(NAME);
    let exe = dir.join(r"bin\app.exe");
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::write(&exe, vec![0u8; 300_000]).unwrap();
    fs::write(dir.join(r"bin\core.dll"), vec![0u8; 200_000]).unwrap();
    fs::write(dir.join("settings.ini"), "[user]\nleft=behind\n").unwrap();
    let uninstaller = dir.join("uninstall.cmd");
    // A sloppy uninstaller: removes the binaries and its Uninstall entry, nothing else.
    fs::write(
        &uninstaller,
        format!("@echo off\r\nrmdir /s /q \"%~dp0bin\"\r\nreg delete \"HKCU\\{UNINSTALL}\" /f >nul\r\nping -n 2 127.0.0.1 >nul\r\n"),
    )
    .unwrap();
    for d in [env("APPDATA").join(NAME), env("LOCALAPPDATA").join(NAME), env("TEMP").join(NAME)] {
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("data.bin"), vec![1u8; 50_000]).unwrap();
    }
    let shortcut = env("APPDATA").join(r"Microsoft\Windows\Start Menu\Programs").join(format!("{NAME}.url"));
    fs::write(&shortcut, format!("[InternetShortcut]\r\nURL=file:///app\r\nIconFile={}\r\nIconIndex=0\r\n", exe.display())).unwrap();

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (k, _) = hkcu.create_subkey(format!(r"Software\{NAME}")).unwrap();
    k.set_value("Theme", &"dark").unwrap();
    let (k, _) = hkcu.create_subkey(format!(r"Software\Classes\{NAME}.Document\shell\open\command")).unwrap();
    k.set_value("", &format!("\"{}\" \"%1\"", exe.display())).unwrap();
    let (k, _) = hkcu.create_subkey(RUN).unwrap();
    k.set_value(NAME, &format!("\"{}\" --tray", exe.display())).unwrap();
    let (k, _) = hkcu.create_subkey(UNINSTALL).unwrap();
    k.set_value("DisplayName", &NAME).unwrap();
    k.set_value("Publisher", &"RustyDrive Testing").unwrap();
    k.set_value("DisplayVersion", &"1.2.3").unwrap();
    k.set_value("InstallLocation", &dir.display().to_string()).unwrap();
    k.set_value("UninstallString", &format!("cmd.exe /c \"{}\"", uninstaller.display())).unwrap();

    if admin {
        let tr = format!("\"{}\" --update", exe.display());
        assert!(quiet("schtasks.exe", &["/Create", "/TN", &format!("{NAME} Updater"), "/TR", &tr, "/SC", "DAILY", "/ST", "03:00", "/F"]));
        let bin = format!("\"{}\" --service", exe.display());
        assert!(quiet("sc.exe", &["create", &format!("{NAME}Svc"), "binPath=", &bin, "start=", "demand"]));
        assert!(quiet(
            "netsh.exe",
            &["advfirewall", "firewall", "add", "rule", &format!("name={NAME}"), "dir=in", "action=allow", &format!("program={}", exe.display())]
        ));
    }
    println!("installed fake app at {}", dir.display());

    // ------------------------------------------------------------ detect
    let list = apps::list();
    let app = list.iter().find(|a| a.name == NAME).expect("fake app not detected in Installed apps");
    println!("detected: {} | dir {:?} | uninstall {:?}", app.name, app.install_dir, app.uninstall_cmd);
    assert_eq!(app.install_dir.as_deref(), Some(dir.as_path()));
    let target = Target::from_app(app, &list);

    // ------------------------------------------------------------ uninstall
    let u = Uninstaller::start(app.uninstall_cmd.as_deref().unwrap()).unwrap();
    let t = std::time::Instant::now();
    while u.running() && t.elapsed().as_secs() < 30 {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(!u.running(), "uninstaller did not finish");
    assert!(!app.still_installed(), "uninstall entry should be gone");
    assert!(!dir.join("bin").exists(), "uninstaller should have removed bin");
    println!("uninstaller finished in {:.1?}; leftovers remain as intended", t.elapsed());

    // ------------------------------------------------------------ find leftovers
    let found = leftovers::find(&target, &|s| println!("  .. {s}"));
    println!("found {} leftovers:", found.len());
    for l in &found {
        println!("  [{:?}] {:<22} {}   ({})", l.confidence, l.category.label(), l.display(), l.reason);
    }
    let has = |pred: &dyn Fn(&Item) -> bool| found.iter().any(|l| l.confidence == Confidence::High && pred(&l.item));
    let path_is = |p: PathBuf| move |i: &Item| matches!(i, Item::Path(x) if *x == p);
    let mut expected: Vec<(&str, bool)> = vec![
        ("install folder", has(&path_is(dir.clone()))),
        ("roaming data", has(&path_is(env("APPDATA").join(NAME)))),
        ("local data", has(&path_is(env("LOCALAPPDATA").join(NAME)))),
        ("temp data", has(&path_is(env("TEMP").join(NAME)))),
        ("start menu shortcut", has(&path_is(shortcut.clone()))),
        ("settings key", has(&|i| matches!(i, Item::RegKey { path, .. } if path == &format!(r"Software\{NAME}")))),
        ("file type", has(&|i| matches!(i, Item::RegKey { path, .. } if path.ends_with(&format!(r"Classes\{NAME}.Document"))))),
        ("startup entry", has(&|i| matches!(i, Item::RegValue { name, .. } if name == NAME))),
    ];
    if admin {
        expected.push(("scheduled task", has(&|i| matches!(i, Item::Task(n) if n.contains(NAME)))));
        expected.push(("service", has(&|i| matches!(i, Item::Service(n) if n == &format!("{NAME}Svc")))));
        expected.push(("firewall rule", has(&|i| matches!(i, Item::FirewallRule { .. }))));
    }
    let unexpected: Vec<String> = found.iter().filter(|l| !l.display().contains(NAME) && !matches!(l.item, Item::FirewallRule { .. })).map(|l| l.display()).collect();
    for (what, ok) in &expected {
        println!("  {} {what}", if *ok { "FOUND  " } else { "MISSING" });
    }
    for u in &unexpected {
        println!("  UNEXPECTED (not the test app!): {u}");
    }

    // ------------------------------------------------------------ remove (only the test app's items)
    let chosen: Vec<_> = found.into_iter().filter(|l| l.display().contains(NAME) || matches!(l.item, Item::FirewallRule { .. })).collect();
    let report = leftovers::remove(chosen, NAME, true, &|_| {});
    let failed: Vec<_> = report.outcomes.iter().filter(|o| o.result.is_err()).collect();
    for f in &failed {
        println!("  FAILED: {} -> {:?}", f.item.display(), f.result);
    }
    let backups = fs::read_dir(&report.backup_dir).map(|r| r.count()).unwrap_or(0);
    println!("backups written: {} files in {}", backups, report.backup_dir.display());

    // ------------------------------------------------------------ verify
    let mut remaining = Vec::new();
    for p in [dir.clone(), env("APPDATA").join(NAME), env("LOCALAPPDATA").join(NAME), env("TEMP").join(NAME), shortcut.clone()] {
        if p.exists() {
            remaining.push(p.display().to_string());
        }
    }
    for key in [format!(r"Software\{NAME}"), format!(r"Software\Classes\{NAME}.Document"), UNINSTALL.to_string()] {
        if hkcu.open_subkey(&key).is_ok() {
            remaining.push(format!(r"HKCU\{key}"));
        }
    }
    if hkcu.open_subkey(RUN).unwrap().get_raw_value(NAME).is_ok() {
        remaining.push("Run value".into());
    }
    if admin {
        if quiet("schtasks.exe", &["/Query", "/TN", &format!("{NAME} Updater")]) {
            remaining.push("scheduled task".into());
        }
        if quiet("sc.exe", &["query", &format!("{NAME}Svc")]) {
            remaining.push("service".into());
        }
        if quiet("netsh.exe", &["advfirewall", "firewall", "show", "rule", &format!("name={NAME}")]) {
            remaining.push("firewall rule".into());
        }
    }
    let all_found = expected.iter().all(|e| e.1);
    println!(
        "\nRESULT: {} | detected all: {} | unexpected matches: {} | removal failures: {} | left on machine: {:?}",
        if all_found && unexpected.is_empty() && failed.is_empty() && remaining.is_empty() { "PASS" } else { "FAIL" },
        all_found,
        unexpected.len(),
        failed.len(),
        remaining
    );
}
