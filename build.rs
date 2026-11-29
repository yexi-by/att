use std::path::PathBuf;

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os == "windows" && target_env == "msvc" {
        let manifest = PathBuf::from(
            std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set"),
        )
        .join("att.exe.manifest");
        println!("cargo::rerun-if-changed={}", manifest.display());
        println!("cargo::rustc-link-arg-bin=att=/MANIFEST:EMBED,ID=1");
        println!(
            "cargo::rustc-link-arg-bin=att=/MANIFESTINPUT:{}",
            manifest.display()
        );
        println!("cargo::rustc-link-arg-bin=att=/STACK:2097152");
    }
}
