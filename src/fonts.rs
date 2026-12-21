//! Uses Windows' own fonts so file names in any script (and symbols) render properly.

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};
use std::sync::Arc;

pub fn install(ctx: &egui::Context) {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
    let dir = std::path::Path::new(&windir).join("Fonts");
    let mut fonts = FontDefinitions::default();

    // Primary UI font first, then fallbacks for symbols, emoji and CJK names.
    let candidates = [
        ("segoe_ui", "segoeui.ttf", true),
        ("segoe_symbol", "seguisym.ttf", false),
        ("segoe_emoji", "seguiemj.ttf", false),
        ("yahei", "msyh.ttc", false),
        ("malgun", "malgun.ttf", false),
        ("meiryo", "meiryo.ttc", false),
    ];
    for (name, file, primary) in candidates {
        let Ok(bytes) = std::fs::read(dir.join(file)) else { continue };
        fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(bytes)));
        let family = fonts.families.entry(FontFamily::Proportional).or_default();
        if primary {
            family.insert(0, name.into());
        } else {
            family.push(name.into());
        }
        if !primary {
            fonts.families.entry(FontFamily::Monospace).or_default().push(name.into());
        }
    }
    ctx.set_fonts(fonts);
}
