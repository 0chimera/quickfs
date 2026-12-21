//! Gives the Windows programs their icon.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("assets/icon.ico")
        .set("ProductName", "QuickFS")
        .set("FileDescription", "QuickFS")
        .compile()
        .expect("can't embed the icon");
}
