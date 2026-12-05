//! Windows: embeds the icon (`assets/app.ico`, drawn by `scripts/make-icon.py`) as the exe's
//! first icon resource, so Explorer, the taskbar and shortcuts show it.

fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=assets/app.rc");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        #[cfg(windows)]
        embed_resource::compile("assets/app.rc", embed_resource::NONE).manifest_optional().expect("compiling the icon resource");
    }
}
