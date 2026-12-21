//! Getting a window on screen on any PC.
//!
//! Older laptops often lack the DirectX 12 / Vulkan / OpenGL 3.3 support wgpu needs. A failed
//! start used to exit silently (there is no console), so each renderer is tried in turn, each
//! in a fresh process because winit allows only one event loop per process. If none works the
//! user gets a message box and a log file.

use eframe::egui_wgpu::{WgpuSetup, WgpuSetupCreateNew, wgpu};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

const ENV: &str = "RUSTYDRIVE_RENDERER";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Renderer {
    /// The graphics card, through DirectX 12, Vulkan or OpenGL.
    Gpu,
    /// Windows' built-in software renderer (WARP), present on every Windows 10/11 PC.
    Software,
    /// OpenGL through egui's own glow backend, for drivers wgpu won't use.
    OpenGl,
}

impl Renderer {
    pub fn from_env() -> Self {
        match std::env::var(ENV).as_deref() {
            Ok("software") => Renderer::Software,
            Ok("opengl") => Renderer::OpenGl,
            _ => Renderer::Gpu,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Renderer::Gpu => "gpu",
            Renderer::Software => "software",
            Renderer::OpenGl => "opengl",
        }
    }

    fn next(self) -> Option<Self> {
        match self {
            Renderer::Gpu => Some(Renderer::Software),
            Renderer::Software => Some(Renderer::OpenGl),
            Renderer::OpenGl => None,
        }
    }

    pub fn configure(self, options: &mut eframe::NativeOptions) {
        if self == Renderer::OpenGl {
            options.renderer = eframe::Renderer::Glow;
            return;
        }
        options.renderer = eframe::Renderer::Wgpu;
        let base = WgpuSetupCreateNew::without_display_handle();
        let mut setup = WgpuSetupCreateNew {
            // egui only draws flat shapes and text: ask for no more than old hardware offers.
            device_descriptor: Arc::new(|adapter| {
                let base = if adapter.get_info().backend == wgpu::Backend::Gl {
                    wgpu::Limits::downlevel_webgl2_defaults()
                } else {
                    wgpu::Limits::downlevel_defaults()
                };
                wgpu::DeviceDescriptor {
                    label: Some("RustyDrive"),
                    required_limits: base.using_resolution(adapter.limits()),
                    ..Default::default()
                }
            }),
            ..base
        };
        if self == Renderer::Software {
            setup.instance_descriptor.backends = wgpu::Backends::DX12;
            setup.native_adapter_selector = Some(Arc::new(|adapters, surface| {
                adapters
                    .iter()
                    .find(|a| a.get_info().device_type == wgpu::DeviceType::Cpu && surface.is_none_or(|s| a.is_surface_supported(s)))
                    .cloned()
                    .ok_or_else(|| "no software renderer (WARP) available".to_string())
            }));
        }
        options.wgpu_options.wgpu_setup = WgpuSetup::CreateNew(setup);
    }
}

fn log_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("RustyDrive").join("startup.log")
}

fn log(line: &str) {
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
        log(&format!("panic ({}): {info}", Renderer::from_env().name()));
        default(info);
    }));
}

pub fn panic_text(p: &Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "unknown panic".into())
}

/// Starting with `renderer` failed: try the next one, or tell the user.
pub fn failed(renderer: Renderer, error: &str) -> ! {
    log(&format!("could not start with the {} renderer: {error}", renderer.name()));
    if let Some(next) = renderer.next()
        && let Ok(exe) = std::env::current_exe()
    {
        log(&format!("retrying with the {} renderer", next.name()));
        match std::process::Command::new(exe).args(std::env::args_os().skip(1)).env(ENV, next.name()).status() {
            Ok(status) => std::process::exit(status.code().unwrap_or(1)),
            Err(e) => log(&format!("could not restart: {e}")),
        }
    }
    message_box(&format!(
        "RustyDrive couldn't open its window on this PC.\n\nThe graphics driver may be too old. Updating it from the PC maker's website or Windows Update usually fixes this.\n\nDetails: {error}\n\nA log was saved to:\n{}",
        log_path().display()
    ));
    std::process::exit(1);
}

fn message_box(text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (text, title) = (wide(text), wide("RustyDrive"));
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR) };
}
