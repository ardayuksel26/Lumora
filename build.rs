//! Embeds `assets/lumora.ico` as the Windows application icon. No-op on other targets.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/lumora.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/lumora.ico");
    if let Err(e) = res.compile() {
        // Fail loudly: a silently icon-less release exe is not what we want.
        panic!("failed to embed Windows icon resource: {e}");
    }
}
