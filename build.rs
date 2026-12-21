use embed_manifest::manifest::ExecutionLevel;
use embed_manifest::{embed_manifest, new_manifest};

fn main() {
    // The GUI needs admin to read the MFT. DISK_SWEEP_NO_ELEVATE=1 skips the manifest
    // (used for UI testing); examples never get it.
    println!("cargo:rerun-if-env-changed=DISK_SWEEP_NO_ELEVATE");
    let no_elevate = std::env::var_os("DISK_SWEEP_NO_ELEVATE").is_some();
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() && !no_elevate {
        embed_manifest(
            new_manifest("DiskSweep")
                .requested_execution_level(ExecutionLevel::RequireAdministrator),
        )
        .expect("unable to embed manifest");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
