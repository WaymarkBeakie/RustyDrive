<div align="center">

# 🦀 RustyDrive

### See what's eating your disk. Then get rid of it properly.

A fast Windows disk-space visualizer and cleaner, written in Rust.
It scans a whole drive in about a second, draws it as a treemap, and removes what you pick:
files, folders, or entire applications along with everything they leave behind.

![Rust](https://img.shields.io/badge/Rust-2024_edition-b7410e?logo=rust&logoColor=white)
![Platform](https://img.shields.io/badge/platform-Windows_10%20%7C%2011-0078d4?logo=windows&logoColor=white)
![GUI](https://img.shields.io/badge/GUI-egui%20%2F%20eframe-6c5ce7)
![Hashing](https://img.shields.io/badge/duplicates-BLAKE3-2ea44f)

</div>

---

## ✨ Features

| | |
|---|---|
| ⚡ **MFT-speed scanning** | Reads the NTFS Master File Table straight off the volume, the same approach WizTree uses. About 900 GB and 650k files scan in under a second. Non-NTFS drives and single folders use a parallel directory walk. |
| ▦ **Treemap + folder tree** | A squarified, cushion-shaded treemap with adjustable detail: folders past the chosen depth become labelled blocks coloured by what fills them, and pass-through folders collapse into one header (`Steam › steamapps › common`). Windows and system files are hidden by default so the map shows your own data. |
| 🗑 **Safe removal** | Uses the Recycle Bin by default, with permanent delete optional. A built-in rule set refuses to touch Windows, boot files, profile roots, Store apps and other critical locations. |
| 📦 **Full uninstaller** | Runs the app's own uninstaller (and tracks any copies of itself it relaunches), then searches for leftovers: folders, registry keys, startup entries, file associations, COM registrations, services, scheduled tasks, shortcuts and firewall rules. |
| 💡 **Cleanup suggestions** | Finds caches, temp files, crash dumps, Windows Update leftovers, shader caches, package-manager caches, stale build output, old installers and large untouched files. |
| ⧉ **Real duplicate detection** | Compares file contents, not names or sizes: exact size, then a partial BLAKE3 hash, then a full BLAKE3 hash. Also finds whole duplicate folders, then picks the best copy to keep and removes the rest in one click. |

---

## 🚀 Getting started

**Requirements:** Windows 10/11 and a recent stable [Rust toolchain](https://rustup.rs) (edition 2024).

```powershell
git clone https://github.com/WaymarkBeakie/RustyDrive.git
cd RustyDrive
cargo build --release
.\target\release\RustyDrive.exe
```

The app always asks for administrator rights (UAC), because reading the MFT needs them.

```powershell
.\target\release\RustyDrive.exe --scan C:          # start scanning a drive right away
.\target\release\RustyDrive.exe --scan D:\Games    # or a single folder
```

### Controls

| Action | How |
|---|---|
| Select | Click a tile or a row |
| Zoom into a folder | Double-click |
| Go up | Breadcrumbs, **⬆ Up**, `Backspace` or `Alt+↑` |
| Remove | **🗑 Remove…**, `Delete`, or right-click → Remove |
| Uninstall an app | **Installed apps** tab, or the "Part of the installed program…" box |
| Change treemap depth | **Detail** selector above the treemap (1–4 levels or every file) |
| Show Windows & system files | Toolbar checkbox (off by default) |

---

## 🛡 How removal stays safe

Removal is designed so that nothing important disappears by accident:

- **Nothing is deleted without a review screen.** Every item is listed with its path and size first.
- **Recycle Bin by default.** Permanent deletion is opt-in.
- **Backups first.** Registry keys and values, services, scheduled tasks and firewall rules are exported to `%LOCALAPPDATA%\RustyDrive\Backups\<date> <name>\` (`.reg` / `.xml` plus a `log.txt`) before anything is removed.
- **Protected locations.** Drive roots, `Windows`, `Program Files`, `ProgramData`, user profile roots, `WindowsApps`, boot and recovery folders, and NTFS metafiles are refused. Known-safe spots inside Windows, like `Temp`, crash dumps and the update download cache, are allowed.
- **Install locations are checked.** Some installers register a folder that isn't really theirs, such as a whole Steam library or a publisher folder shared with other apps. Those are never treated as the app's folder.
- **Confidence levels.** Leftovers matched through the install folder are ticked. Matches by similar name are shown but left unticked, and need an extra confirmation.
- **Locked files** can be scheduled for deletion at the next restart.

<details>
<summary><b>What the leftover search covers</b></summary>

- Folders in Program Files, Common Files, Steam libraries (from `libraryfolders.vdf`), `AppData` (Roaming, Local, LocalLow), ProgramData, Temp, Documents, My Games and Saved Games
- Start menu and desktop shortcuts that point into the install folder or carry the app's name
- `HKCU` / `HKLM` `Software` keys (including WOW6432Node and publisher sub-keys)
- `Run` / `RunOnce` startup entries and App Paths
- File-type handlers, ProgIDs and COM classes whose program lives in the install folder
- Windows services, scheduled tasks and firewall rules that run the app's executables

</details>

---

## ⧉ How duplicate detection works

```mermaid
flowchart LR
    A[All files in scan] -->|same exact size| B[Size groups]
    B -->|BLAKE3 of first + last 16 KB| C[Candidates]
    C -->|BLAKE3 of whole file| D[Duplicate groups]
    D -->|same names + same hashes, recursively| E[Duplicate folders]
```

- Only files that share an exact size with another file are ever read, and large ones are read in full only if their first and last 16 KB already match.
- **Hard links** (one file, two names) are recognised by file ID and not reported.
- **OneDrive online-only files** are skipped, so nothing gets downloaded.
- A duplicate nested inside an already-reported duplicate folder isn't listed twice.
- Copies that belong to **installed software** (Python environments, `node_modules`, Program Files, AppData, game libraries, model caches) are flagged ⚠ and never auto-selected.

### One-click cleanup

The Duplicates tab opens with a single summary, *"You can free up 22.5 GB"*, and one button. The full list stays hidden behind *Show me what will be removed*. To keep that button safe for anyone to press, a copy is only selected automatically when:

- it's a **personal file**: photos, video, music, documents, archives or ISOs, or a folder made only of those;
- it's **not part of a program or project**: not beside an `.exe`/`.dll`, not in a hidden tool folder like `.cache`, and not inside a git, Cargo, npm, Python, Unreal, Unity or Visual Studio project;
- the copies **aren't kept together on purpose**. A sample pack that ships the same loop in two subfolders is left alone, unless one copy is plainly named `- Copy` or `(2)`, or sits in Downloads or Temp.

From each group it keeps the **best guess at the original**: the copy with the original name rather than `photo - Copy.jpg` or `photo (2).jpg`, and outside Downloads, Temp, the Recycle Bin and backup folders. Ties go to the shortest path, then the oldest copy. Expanding a group says why that copy was kept. Everything else can still be ticked by hand.
- **Right before deletion**, each marked copy is compared byte-for-byte with the copy being kept. If they differ, or the kept copy is gone, it is skipped. At least one copy of every group is always kept.

---

## 💡 Cleanup suggestions

| Category | Default | Examples |
|---|---|---|
| Temporary files | ✅ ticked | `%TEMP%`, `Windows\Temp` (anything changed in the last 24 h stays unticked) |
| Windows Update downloads | ✅ ticked | `SoftwareDistribution\Download` |
| Crash dumps & error reports | ✅ ticked | `MEMORY.DMP`, Minidump, LiveKernelReports, WER, `CrashDumps` |
| Browser caches | ✅ ticked | Chrome, Edge, Brave, Vivaldi, Opera, Firefox (history, logins and bookmarks untouched) |
| App caches | ✅ ticked | Discord, VS Code, Slack, Spotify, Steam, Epic, thumbnail cache |
| Shader caches | ✅ ticked | DirectX, NVIDIA, AMD, Intel |
| Package-manager caches | ✅ ticked | pip, uv, npm, Yarn, NuGet, Cargo, Gradle, Maven, Go |
| Project build output | ☐ review | `target`, `node_modules`, Unreal `Intermediate` / `DerivedDataCache`, `.vs`, `bin`/`obj`, CMake builds |
| Old downloads | ☐ review | Installers and archives in Downloads older than 30 days |
| Large old files | ☐ review | Files over 500 MB not modified in a year |
| `Windows.old` | ☐ review | A previous Windows installation |
| Hibernation file | ℹ info | `hiberfil.sys`, with the `powercfg /h off` hint |

---

## 🧱 Architecture

```
src/
├── main.rs, app.rs        GUI entry point and main window
├── treemap_view.rs        treemap drawing and interaction
├── tree_view.rs           virtualised folder tree
├── apps_view.rs           installed-apps tab
├── cleanup_view.rs        suggestions and duplicates tabs
├── removal_ui.rs          delete / uninstall / review dialogs
│
├── mft.rs                 raw NTFS Master File Table reader
├── walk.rs                parallel directory walker (fallback)
├── scan.rs                picks MFT or walk, progress reporting
├── tree.rs                arena-based size tree
├── treemap.rs             squarified treemap layout (UI-agnostic)
├── kind.rs                file-type classification and colours
├── drives.rs              volume enumeration
│
├── safety.rs              protected-path rules
├── remove.rs              Recycle Bin, permanent delete, registry, services, tasks, firewall
├── apps.rs                installed apps and the job-object uninstaller runner
├── leftovers.rs           leftover search and removal
├── suggest.rs             cleanup suggestions
├── dupes.rs               duplicate finder
└── bulk.rs                verified multi-item deletion
```

Everything except the GUI lives in the library crate (`src/lib.rs`), so it can be tested and driven headlessly.

---

## 🧪 Development

```powershell
cargo test                                                        # unit tests
cargo clippy --all-targets
cargo run --release --example scan_cli -- --walk D:\SomeFolder    # headless scan, no admin needed
cargo run --release --example leftovers_dry_run -- "obs studio"   # read-only: what an uninstall would offer
cargo run --release --example suggest_cli -- D:\ --dupes          # read-only: suggestions and duplicates
cargo run --release --example suggest_cli -- D:\ --dupes --plan   # also print what one-click cleanup would remove
cargo run --release --example e2e_fake_app                        # installs a fake app, uninstalls it, verifies cleanup
```

`e2e_fake_app` only touches things named `RustyDriveTestApp`. Run it from an elevated shell to also cover services, scheduled tasks and firewall rules.

To build a copy without the admin manifest (for UI automation):

```powershell
$env:RUSTYDRIVE_NO_ELEVATE = 1; cargo build --release --target-dir target\ui-test
```

---

## 🗺 Limitations

- Windows only.
- Microsoft Store (MSIX) apps aren't uninstalled here. Use Settings → Apps.
- The leftover search covers the current user's profile, not other accounts.
- Drivers aren't handled.

---

## 🙏 Built with

[eframe / egui](https://github.com/emilk/egui) ·
[rayon](https://github.com/rayon-rs/rayon) ·
[BLAKE3](https://github.com/BLAKE3-team/BLAKE3) ·
[windows-sys](https://github.com/microsoft/windows-rs) ·
[winreg](https://github.com/gentoo90/winreg-rs) ·
[rfd](https://github.com/PolyMeilex/rfd)
