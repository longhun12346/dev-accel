fn main() {
    // `build.rs` runs on the host, so `#[cfg(windows)]` alone also fires when
    // cross-compiling from Windows to macOS. Inspect Cargo's target metadata
    // before invoking the Windows resource compiler.
    #[cfg(windows)]
    if std::env::var_os("CARGO_CFG_TARGET_OS").as_deref() == Some(std::ffi::OsStr::new("windows")) {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "dev-accel");
        res.set("FileDescription", "dev-accel 本地智能加速网关");
        res.compile().expect("failed to compile Windows resources");
    }
}
