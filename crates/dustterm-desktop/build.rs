//! Puts the icon and the version into the Windows program and sets the size of its stack.

use std::env;

fn main() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_os == "windows" {
        println!("cargo:rerun-if-changed=dustterm.rc");
        println!("cargo:rerun-if-changed=../../resources/icons/icon.ico");
        embed_resource::compile_for("dustterm.rc", ["dustterm"], embed_resource::NONE)
            .manifest_required()
            .unwrap();
    }

    if target_os == "windows" && target_env == "msvc" {
        println!("cargo:rustc-link-arg-bin=dustterm=/STACK:8388608");
    }
}
