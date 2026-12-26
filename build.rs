//! Puts the icon in the exe. A pinned taskbar button and Explorer show that one, not the window's.
fn main() {
    println!("cargo:rerun-if-changed=assets/siphon.ico");
    winresource::WindowsResource::new().set_icon("assets/siphon.ico").compile().expect("icon");
}
