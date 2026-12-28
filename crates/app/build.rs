//! Embeds assets/icon.ico as the mu-app.exe icon (Explorer, shortcuts, the running window). Needs windres (w64devkit) on the GNU toolchain.
fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    println!("cargo:rerun-if-changed=app.rc");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("app.rc", embed_resource::NONE).manifest_optional().unwrap();
    }
}
