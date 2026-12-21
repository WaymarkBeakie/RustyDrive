<p align="center">
  <img src="assets/logo.png" alt="RustyDrive" width="280">
</p>

<p align="center">
  A disk space visualizer and cleaner for Windows, written in Rust.
</p>

---

RustyDrive scans a drive, shows you what's taking up the space as a treemap, and lets you
remove it. That includes whole programs: it runs the program's own uninstaller and then hunts
down the folders, registry keys and other bits it left behind.

I wanted something I could hand to a non-technical family member, so the defaults lean
heavily towards safety. Windows and system files are hidden, everything goes to the Recycle
Bin, and nothing is removed without a screen that lists exactly what will happen.

## What it does

**Scans fast.** On NTFS drives it reads the Master File Table directly instead of walking
every folder, so a full drive with hundreds of thousands of files takes a few seconds.
Other drives and single folders fall back to a parallel directory walk.

**Shows where the space went.** The treemap opens a few folder levels deep (you can change
this). Deeper folders are drawn as single labelled blocks, coloured by what's mostly inside
them, and chains like `Steam > steamapps > common` collapse into one header. The folder tree
next to it is sorted by size.

**Removes things properly.** Files and folders go to the Recycle Bin by default. For
installed programs, it runs the uninstaller and then searches for leftovers, which you review
before anything is deleted.

**Suggests what to clean.** Temp files, crash dumps, browser and app caches, the Windows
Update download cache, old installers in Downloads, stale build output and so on. The
obviously safe ones come pre-ticked; the rest need a look first.

**Finds real duplicates.** It compares file contents, not names, and can clean them up in
one click (more on how it decides below).

## Getting started

You need Windows 10 or 11 and a recent [Rust toolchain](https://rustup.rs).

```powershell
git clone https://github.com/WaymarkBeakie/RustyDrive.git
cd RustyDrive
cargo build --release
.\target\release\RustyDrive.exe
```

`RustyDrive.exe` is fully self-contained (about 12 MB): it doesn't need Rust or the Visual C++
runtime, so you can copy that one file to another PC and run it. On older PCs whose graphics
driver can't handle it (or crashes), it tries DirectX 12, Vulkan, OpenGL and finally Windows'
built-in software renderer, and remembers which one worked. If none of them do, it says so. Every start is logged to
`%LOCALAPPDATA%\RustyDrive\startup.log`, along with the Windows version and graphics driver.

It asks for administrator rights on launch, since reading the MFT needs them. You can also
start a scan straight away:

```powershell
.\target\release\RustyDrive.exe --scan C:
.\target\release\RustyDrive.exe --scan D:\Games
```

### Controls

| To do this                  | Do this                                             |
|-----------------------------|-----------------------------------------------------|
| Select something            | Click a tile or a row                               |
| Open a folder               | Double-click it                                     |
| Go back up                  | Breadcrumbs, **Up**, `Backspace` or `Alt+Up`        |
| Remove                      | **Remove...**, `Delete`, or right-click > Remove    |
| Uninstall a program         | **Installed apps** tab                              |
| Show more or less detail    | **Detail** dropdown above the treemap               |
| Show Windows/system files   | Checkbox in the toolbar (off by default)            |

## Safety

- Every removal shows a review screen first, with paths and sizes.
- Recycle Bin by default. Permanent delete is opt-in.
- Before touching the registry, services, scheduled tasks or firewall rules, RustyDrive
  exports them to `%LOCALAPPDATA%\RustyDrive\Backups\<date> <name>\`, with a `log.txt`
  describing what was removed. Double-click a `.reg` file there to put registry entries back.
- Some places are always off limits: drive roots, `Windows`, `Program Files`, `ProgramData`,
  user profile roots, `WindowsApps`, boot and recovery folders. A few known-safe spots inside
  Windows (Temp, crash dumps, the update cache) are allowed.
- Some installers claim a folder that isn't really theirs, like a whole Steam library. Those
  folders are never treated as belonging to the program.
- Leftovers found through the install folder are ticked. Ones that only match by name are
  shown unticked and need an extra confirmation.
- Files that are in use can be scheduled for deletion on the next restart.

<details>
<summary>Where the leftover search looks</summary>

- Program Files, Common Files and Steam libraries
- `AppData` (Roaming, Local, LocalLow), ProgramData, Temp, Documents, My Games, Saved Games
- Start menu and desktop shortcuts
- `HKCU` and `HKLM` `Software` keys, including WOW6432Node and publisher sub-keys
- `Run`/`RunOnce` startup entries and App Paths
- File associations, ProgIDs and COM classes pointing into the install folder
- Services, scheduled tasks and firewall rules that run the program's executables

</details>

## How duplicates are found

Two files only count as duplicates if every byte matches. To avoid reading the whole drive,
it narrows things down in stages and only reads more when the cheaper check still matches:

```
  every file in the scan
          |
          |  group by exact size            (no reading yet)
          v
  files that share a size
          |
          |  hash the first and last 16 KB  (a tiny read per file)
          v
  likely duplicates
          |
          |  hash the whole file            (BLAKE3)
          v
  duplicate files
          |
          |  same names and same contents, all the way down
          v
  duplicate folders
```

A few things it handles along the way:

- Hard links (one file under two names) are recognised and not reported.
- OneDrive "online-only" files are skipped, so nothing gets downloaded.
- If a whole folder is a duplicate, the files inside it aren't listed again separately.
- Right before anything is deleted, it's compared byte for byte with the copy being kept.
  If they don't match, or the kept copy is gone, it's skipped.

### The one-click cleanup

The Duplicates tab shows a summary ("You can free up 22.5 GB") and one button. The full list
is there if you want it, behind *Show me what will be removed*.

For each set of copies it keeps its best guess at the original. That means the one with the
original name rather than `photo - Copy.jpg` or `photo (2).jpg`, and not the one sitting in
Downloads, Temp or a backup folder. After that it prefers the shortest path, then the oldest
file. Open a group and it tells you why it kept that copy.

To make the button safe for anyone to press, a copy is only picked automatically if all of
these are true:

- It's a personal file: photos, videos, music, documents, archives, ISOs, or a folder of them.
- It isn't part of a program or project. Nothing next to an `.exe` or `.dll`, nothing in
  hidden tool folders like `.cache`, nothing inside a git, Python, Node, Rust, Unreal, Unity
  or Visual Studio project.
- The copies weren't kept together on purpose. A sample pack that ships the same loop in two
  subfolders is left alone, unless one copy is obviously named as a copy or is in Downloads.

Anything else still shows up in the list and can be ticked by hand. Installers saved straight
into Downloads (`setup (1).exe`) count as personal files, since a second copy is just clutter.

### Cleaning up one folder

Above the summary, *Where are the duplicates?* shows a bar for each folder that holds extra
copies: green for what the button would remove, grey for copies left alone. Click a bar to
look inside that folder, or use the shortcuts for Downloads, Desktop, Documents and so on.

Once you're inside a folder, the button only removes copies in that folder ("Remove 9 copies
from Downloads"). Copies elsewhere aren't touched, and the best copy is never removed just
because it happens to be in the folder you picked.

## Cleanup suggestions

| Category                  | Ticked by default? | Examples                                                         |
|---------------------------|--------------------|------------------------------------------------------------------|
| Temporary files           | Yes                | `%TEMP%`, `Windows\Temp` (files changed in the last day are not) |
| Windows Update downloads  | Yes                | `SoftwareDistribution\Download`                                  |
| Crash dumps               | Yes                | `MEMORY.DMP`, Minidump, WER reports                              |
| Browser caches            | Yes                | Chrome, Edge, Brave, Firefox and others (history is untouched)   |
| App caches                | Yes                | Discord, VS Code, Slack, Spotify, Steam, thumbnail cache         |
| Shader caches             | Yes                | DirectX, NVIDIA, AMD, Intel                                      |
| Package manager caches    | Yes                | pip, uv, npm, Yarn, NuGet, Cargo, Gradle, Maven, Go              |
| Build output in projects  | No                 | `target`, `node_modules`, Unreal `Intermediate`, `bin`/`obj`     |
| Old downloads             | No                 | Installers and archives in Downloads older than 30 days          |
| Large old files           | No                 | Over 500 MB and untouched for a year                             |
| `Windows.old`             | No                 | A previous Windows installation                                  |
| Hibernation file          | Info only          | `hiberfil.sys`, with how to turn hibernation off                 |

## Project layout

Everything apart from the GUI lives in the library crate, so it can be tested without a window.

```
src/
  main.rs, app.rs      window and main layout
  treemap_view.rs      treemap drawing and input
  tree_view.rs         folder tree
  apps_view.rs         installed apps tab
  cleanup_view.rs      suggestions and duplicates tabs
  removal_ui.rs        delete, uninstall and review dialogs

  mft.rs               NTFS Master File Table reader
  walk.rs              parallel directory walk (fallback)
  scan.rs              picks MFT or walk, reports progress
  tree.rs              size tree
  treemap.rs           treemap layout
  kind.rs              file types and colours
  drives.rs            drive list

  safety.rs            protected paths
  remove.rs            Recycle Bin, registry, services, tasks, firewall
  apps.rs              installed programs and running uninstallers
  leftovers.rs         leftover search
  suggest.rs           cleanup suggestions
  dupes.rs             duplicate finder
  bulk.rs              deleting many items with verification
```

## Development

```powershell
cargo test
cargo clippy --all-targets
cargo run --release --example scan_cli -- --walk D:\SomeFolder     # scan without admin
cargo run --release --example leftovers_dry_run -- "obs studio"    # what an uninstall would find
cargo run --release --example suggest_cli -- D:\ --dupes --plan    # what cleanup would remove
cargo run --release --example e2e_fake_app                         # install, uninstall and check a fake app
```

None of the examples delete anything except `e2e_fake_app`, which only touches things named
`RustyDriveTestApp`. Run it elevated to also cover services, tasks and firewall rules.

For UI testing you can build without the admin prompt:

```powershell
$env:RUSTYDRIVE_NO_ELEVATE = 1; cargo build --release --target-dir target\ui-test
```

## Limitations

- Windows only.
- Microsoft Store apps aren't uninstalled here; use Settings > Apps.
- The leftover search only looks at the current user's profile.
- Drivers aren't handled.

## Built with

[egui](https://github.com/emilk/egui), [rayon](https://github.com/rayon-rs/rayon),
[BLAKE3](https://github.com/BLAKE3-team/BLAKE3), [windows-sys](https://github.com/microsoft/windows-rs),
[winreg](https://github.com/gentoo90/winreg-rs) and [rfd](https://github.com/PolyMeilex/rfd).
