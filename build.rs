//! On Windows, embeds `assets/icon.ico` in the executable. Explorer and the
//! taskbar show it, and GPUI loads it for the window (it asks for the icon
//! with resource id 1, which is the id used here).

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon_with_id("assets/icon.ico", "1");
        resource.set("ProductName", "rosh");
        resource.set("FileDescription", "rosh terminal");
        resource.compile().expect("cannot embed the icon in rosh.exe");
    }
}
