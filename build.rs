fn main() {
    #[cfg(windows)]
    {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "dev-accel");
        res.set("FileDescription", "dev-accel 本地智能加速网关");
        res.compile().expect("failed to compile Windows resources");
    }
}
