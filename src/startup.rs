//! Getting a window on screen on any PC.
//!
//! Older laptops often lack the DirectX 12 / Vulkan / OpenGL support wgpu needs, and some old
//! graphics drivers crash the process outright while being probed. So the exe starts as a
//! small launcher that runs the app itself as a child process, one renderer at a time, until
//! one gets a window open. Each attempt needs its own process anyway: winit allows only one
//! event loop per process. Everything is logged, since there is no console.

use eframe::egui_wgpu::{WgpuSetup, WgpuSetupCreateNew, wgpu};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

const ENV: &str = "RUSTYDRIVE_RENDERER";
/// Exit code of the app when the renderer reported an error (rather than crashing).
pub const START_FAILED: i32 = 3;
const OPENED: &str = "window opened";
const CLOSED: &str = "closed by the user";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Renderer {
    /// The graphics card through DirectX 12: the most reliable choice on Windows.
    Dx12,
    /// The graphics card through Vulkan.
    Vulkan,
    /// The graphics card through OpenGL (egui's own glow backend).
    OpenGl,
    /// Windows' built-in software renderer (WARP): works everywhere, but slow.
    Software,
}

/// Fastest first. Each graphics API gets its own attempt because old drivers can crash in one
/// (often Vulkan or OpenGL) even when another works, and wgpu would otherwise start them all.
const ORDER: [Renderer; 4] = [Renderer::Dx12, Renderer::Vulkan, Renderer::OpenGl, Renderer::Software];

impl Renderer {
    fn parse(s: &str) -> Option<Self> {
        ORDER.into_iter().find(|r| r.name() == s.trim())
    }

    /// The renderer this process should use, or None for the launcher.
    pub fn for_this_process() -> Option<Self> {
        std::env::var(ENV).ok().and_then(|v| Self::parse(&v))
    }

    pub fn name(self) -> &'static str {
        match self {
            Renderer::Dx12 => "dx12",
            Renderer::Vulkan => "vulkan",
            Renderer::OpenGl => "opengl",
            Renderer::Software => "software",
        }
    }

    pub fn configure(self, options: &mut eframe::NativeOptions) {
        if self == Renderer::OpenGl {
            options.renderer = eframe::Renderer::Glow;
            return;
        }
        options.renderer = eframe::Renderer::Wgpu;
        let (backends, software) = match self {
            Renderer::Vulkan => (wgpu::Backends::VULKAN, false),
            Renderer::Software => (wgpu::Backends::DX12, true),
            _ => (wgpu::Backends::DX12, false),
        };
        let mut setup = WgpuSetupCreateNew {
            // egui only draws flat shapes and text: ask for no more than old hardware offers.
            device_descriptor: Arc::new(|adapter| wgpu::DeviceDescriptor {
                label: Some("RustyDrive"),
                required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
                ..Default::default()
            }),
            // A real graphics card, unless asked for the software one, so a slow fallback is
            // never picked by accident.
            native_adapter_selector: Some(Arc::new(move |adapters, surface| {
                let usable = |a: &&wgpu::Adapter| surface.is_none_or(|s| a.is_surface_supported(s));
                let rank = |a: &wgpu::Adapter| match a.get_info().device_type {
                    wgpu::DeviceType::DiscreteGpu => 0,
                    wgpu::DeviceType::IntegratedGpu => 1,
                    _ => 2,
                };
                adapters
                    .iter()
                    .filter(usable)
                    .filter(|a| (a.get_info().device_type == wgpu::DeviceType::Cpu) == software)
                    .min_by_key(|a| rank(a))
                    .cloned()
                    .ok_or_else(|| if software { "no software renderer (WARP) available" } else { "no graphics card found for this API" }.to_string())
            })),
            ..WgpuSetupCreateNew::without_display_handle()
        };
        setup.instance_descriptor.backends = backends;
        options.wgpu_options.wgpu_setup = WgpuSetup::CreateNew(setup);
    }
}

fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("RustyDrive")
}

/// The renderer that last opened a window and the graphics drivers at the time. It is tried
/// first next time, so a PC whose driver crashes doesn't go through the crash on every start.
fn remembered_path() -> PathBuf {
    data_dir().join("renderer.txt")
}

fn log_path() -> PathBuf {
    data_dir().join("startup.log")
}

pub fn log(line: &str) {
    let path = log_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let _ = writeln!(f, "[{secs}] {line}");
    }
}

/// Panics are written to the log, since there is no console to print them to.
pub fn install_panic_log() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log(&format!("panic: {info}"));
        default(info);
    }));
}

pub fn panic_text(p: &Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "unknown panic".into())
}

/// Runs the app with each renderer in turn until one opens a window.
pub fn launch() -> ! {
    // A few lines per start; start over once it gets big.
    if std::fs::metadata(log_path()).is_ok_and(|m| m.len() > 256 * 1024) {
        let _ = std::fs::remove_file(log_path());
    }
    log(&format!("RustyDrive {} launching. {}", env!("CARGO_PKG_VERSION"), system_info()));
    let Ok(exe) = std::env::current_exe() else {
        message_box("RustyDrive couldn't find its own program file.");
        std::process::exit(1);
    };
    let mut failures = Vec::new();
    // Forgotten when the graphics driver changes: an update may fix what crashed before.
    let remembered = std::fs::read_to_string(remembered_path())
        .ok()
        .and_then(|s| s.split_once('\n').filter(|(_, drivers)| *drivers == graphics()).and_then(|(name, _)| Renderer::parse(name)));
    let order: Vec<Renderer> = remembered.into_iter().chain(ORDER.into_iter().filter(|r| Some(*r) != remembered)).collect();
    for renderer in order {
        let before = std::fs::metadata(log_path()).map(|m| m.len()).unwrap_or(0);
        let status = match std::process::Command::new(&exe).args(std::env::args_os().skip(1)).env(ENV, renderer.name()).status() {
            Ok(s) => s,
            Err(e) => {
                log(&format!("could not start the app: {e}"));
                failures.push(format!("couldn't start: {e}"));
                break;
            }
        };
        let code = status.code().unwrap_or(1);
        if code == 0 {
            std::process::exit(0);
        }
        let since = log_since(before);
        let what = describe_exit(code);
        log(&format!("{} renderer: the app exited with {what}", renderer.name()));
        if since.contains(CLOSED) {
            std::process::exit(0); // it crashed while shutting down: nothing the user would miss
        }
        let opened = since.contains(OPENED);
        if opened {
            // It was running fine and then crashed: not a graphics start-up problem.
            message_box(&format!("RustyDrive closed unexpectedly ({what}).\n\nA log was saved to:\n{}", log_path().display()));
            std::process::exit(code);
        }
        failures.push(format!("{}: {what}", renderer.name()));
    }
    message_box(&format!(
        "RustyDrive couldn't open its window on this PC.\n\nThe graphics driver may be too old. Updating it from the PC maker's website or Windows Update usually fixes this.\n\nWhat happened:\n{}\n\nA log was saved to:\n{}",
        failures.join("\n"),
        log_path().display()
    ));
    std::process::exit(1);
}

fn log_since(offset: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let mut out = String::new();
    if let Ok(mut f) = std::fs::File::open(log_path())
        && f.seek(SeekFrom::Start(offset)).is_ok()
    {
        let _ = f.read_to_string(&mut out);
    }
    out
}

fn describe_exit(code: i32) -> String {
    let why = match code as u32 {
        3 => "the graphics setup failed",
        0xC000_0005 => "a crash (access violation), often inside the graphics driver",
        0xC000_001D => "a crash (illegal instruction): the processor lacks an instruction",
        0xC000_0135 => "a missing DLL",
        0xC000_0409 => "a crash (stack buffer overrun / fail-fast)",
        0xC000_00FD => "a crash (stack overflow)",
        _ => "an unexpected exit",
    };
    format!("code 0x{:08X}, {why}", code as u32)
}

/// Windows version, processor and graphics adapters, to make sense of a log sent in by a user.
fn system_info() -> String {
    use winreg::RegKey;
    use winreg::enums::HKEY_LOCAL_MACHINE;
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let get = |path: &str, name: &str| hklm.open_subkey(path).and_then(|k| k.get_value::<String, _>(name)).unwrap_or_default();
    let nt = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    format!(
        "Windows: {} {} build {}. CPU: {}. Graphics: {}.",
        get(nt, "ProductName"),
        get(nt, "DisplayVersion"),
        get(nt, "CurrentBuild"),
        get(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString").trim(),
        graphics()
    )
}

/// Graphics adapters and driver versions, from the display adapter driver keys.
fn graphics() -> String {
    use winreg::RegKey;
    use winreg::enums::HKEY_LOCAL_MACHINE;
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let mut gpus = Vec::new();
    if let Ok(class) = hklm.open_subkey(r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}") {
        for name in class.enum_keys().flatten().filter(|n| n.chars().all(|c| c.is_ascii_digit())) {
            if let Ok(k) = class.open_subkey(&name) {
                let desc: String = k.get_value("DriverDesc").unwrap_or_default();
                let ver: String = k.get_value("DriverVersion").unwrap_or_default();
                if !desc.is_empty() {
                    gpus.push(format!("{desc} (driver {ver})"));
                }
            }
        }
    }
    if gpus.is_empty() { "unknown".to_string() } else { gpus.join(", ") }
}

/// Wraps the app to note in the log once the first frame has been drawn.
pub struct Opened<A> {
    app: A,
    renderer: Renderer,
    logged: bool,
}

impl<A> Opened<A> {
    pub fn new(app: A, renderer: Renderer) -> Self {
        Opened { app, renderer, logged: false }
    }
}

impl<A: eframe::App> eframe::App for Opened<A> {
    fn ui(&mut self, ui: &mut eframe::egui::Ui, frame: &mut eframe::Frame) {
        self.app.ui(ui, frame);
        if !self.logged {
            self.logged = true;
            log(&format!("{OPENED} with the {} renderer", self.renderer.name()));
            let _ = std::fs::write(remembered_path(), format!("{}\n{}", self.renderer.name(), graphics()));
        }
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        self.app.on_exit(gl);
        log(CLOSED);
        // Leave now rather than tearing down the renderer: some old graphics drivers crash
        // while doing that, which would look like the app crashing.
        std::process::exit(0);
    }
}

fn message_box(text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (text, title) = (wide(text), wide("RustyDrive"));
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR) };
}
