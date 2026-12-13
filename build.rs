fn main() {
    let mut res = winresource::WindowsResource::new();
    res.set("FileDescription", "DualSenseMini - Sony DualSense tray app");
    res.set("ProductName", "DualSenseMini");
    res.set("CompanyName", "Bonbrake");
    res.set("OriginalFilename", "dualsense-mini.exe");
    res.set_icon("assets/dualsense-mini.ico");
    res.set_manifest_file("app.manifest");
    res.compile().unwrap();
}
