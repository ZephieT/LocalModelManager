fn main() {
    // Listing the app's own commands gives each one a permission, which the capability
    // grants to the page served from the local gateway.
    let commands = tauri_build::AppManifest::new().commands(&[
        "update_state",
        "update_check",
        "update_download",
        "update_install",
        "update_cancel",
        "update_now",
        "desktop_state",
        "desktop_autostart",
        "desktop_try_notification",
        "desktop_reduce_transparency",
    ]);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(commands)).expect("tauri build script failed");
}
