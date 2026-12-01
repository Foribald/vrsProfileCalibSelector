//! Embeds the application icon (and version info) in the exe, so Windows Explorer, the taskbar
//! and Alt-Tab show it.

fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/app.ico")
            .set("ProductName", "VRS Profile & Calibration Selector")
            .set("FileDescription", "VRS Profile & Calibration Selector");
        if let Err(e) = res.compile() {
            panic!("embedding the icon failed: {e}");
        }
    }
}
