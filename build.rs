use embed_manifest::manifest::ExecutionLevel;
use embed_manifest::{embed_manifest, new_manifest};

fn main() {
    // The GUI needs admin to read the MFT. RUSTYDRIVE_NO_ELEVATE=1 skips the manifest
    // (used for UI testing); examples never get it.
    println!("cargo:rerun-if-env-changed=RUSTYDRIVE_NO_ELEVATE");
    let no_elevate = std::env::var_os("RUSTYDRIVE_NO_ELEVATE").is_some();
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() && !no_elevate {
        embed_manifest(
            new_manifest("RustyDrive")
                .requested_execution_level(ExecutionLevel::RequireAdministrator),
        )
        .expect("unable to embed manifest");
    }
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        // Icon and version info shown by Explorer and the taskbar.
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico").set("FileDescription", "RustyDrive").set("ProductName", "RustyDrive");
        res.compile().expect("unable to embed icon");
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");
}
