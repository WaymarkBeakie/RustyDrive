//! Dark title bar on PCs set to light mode.
//!
//! The title bar is drawn by Windows and follows the system's light/dark setting. winit's own
//! dark mode switch uses undocumented calls that some Windows builds only half apply in light
//! mode (a white bar with white buttons), so set the documented DWM attributes as well.

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};

/// Same grey as egui's dark panels, as a COLORREF (0x00BBGGRR).
const CAPTION: u32 = 0x001B_1B1B;
const TEXT: u32 = 0x00E6_E6E6;
/// Attribute number of DWMWA_USE_IMMERSIVE_DARK_MODE on Windows 10 before build 18985.
const OLD_DARK_MODE: u32 = 19;

pub fn make_dark(cc: &eframe::CreationContext<'_>) {
    let Ok(handle) = cc.window_handle() else { return };
    let RawWindowHandle::Win32(h) = handle.as_raw() else { return };
    let hwnd = h.hwnd.get() as *mut core::ffi::c_void;
    let set = |attr: u32, value: u32| unsafe {
        DwmSetWindowAttribute(hwnd, attr, (&value as *const u32).cast(), size_of::<u32>() as u32) == 0
    };
    if !set(DWMWA_USE_IMMERSIVE_DARK_MODE as u32, 1) {
        set(OLD_DARK_MODE, 1);
    }
    // Windows 11 only; older versions refuse these and keep the dark-mode colours.
    set(DWMWA_CAPTION_COLOR as u32, CAPTION);
    set(DWMWA_TEXT_COLOR as u32, TEXT);
}
