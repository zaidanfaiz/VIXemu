//! Conditionally links prebuilt Android FEXCore (`libFEXCore.a`,
//! `libFEXCore_Base.a`, `libJemallocDummy.a`, and transitive static deps) plus
//! `libvixemu_fex_shim.a` when `VICTORY_FEXCORE_DIR` is provided.

use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(victory_fexcore)");
    println!("cargo:rerun-if-env-changed=VICTORY_FEXCORE_DIR");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("android") {
        return;
    }
    let Ok(dir) = env::var("VICTORY_FEXCORE_DIR") else {
        return;
    };
    let dir = PathBuf::from(dir);
    let fex_lib = dir.join("libFEXCore.a");
    let shim_lib = dir.join("libvixemu_fex_shim.a");
    if !fex_lib.is_file() || !shim_lib.is_file() {
        println!(
            "cargo:warning=VICTORY_FEXCORE_DIR ({}) is missing libFEXCore.a or libvixemu_fex_shim.a; using StubFexBackend",
            dir.display()
        );
        return;
    }

    println!("cargo:rerun-if-changed={}", dir.display());
    println!("cargo:rustc-cfg=victory_fexcore");
    println!("cargo:rustc-link-search=native={}", dir.display());

    println!("cargo:rustc-link-lib=static=vixemu_fex_shim");
    println!("cargo:rustc-link-lib=static=FEXCore");

    let mut extra_libs: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if let Some(stem) = name.strip_prefix("lib").and_then(|s| s.strip_suffix(".a"))
                && !matches!(
                    stem,
                    "vixemu_fex_shim" | "FEXCore" | "FEXCore_Base" | "JemallocDummy" | "c++_static" | "c++abi"
                )
            {
                extra_libs.push(stem.to_owned());
            }
        }
    }
    extra_libs.sort();

    if dir.join("libFEXCore_Base.a").is_file() {
        println!("cargo:rustc-link-lib=static=FEXCore_Base");
    }
    if dir.join("libJemallocDummy.a").is_file() {
        println!("cargo:rustc-link-lib=static=JemallocDummy");
    }
    for lib in &extra_libs {
        println!("cargo:rustc-link-lib=static={lib}");
    }
    if dir.join("libFEXCore_Base.a").is_file() {
        println!("cargo:rustc-link-lib=static=FEXCore_Base");
    }
    if dir.join("libJemallocDummy.a").is_file() {
        println!("cargo:rustc-link-lib=static=JemallocDummy");
    }
    if dir.join("libc++_static.a").is_file() {
        println!("cargo:rustc-link-lib=static=c++_static");
    }
    if dir.join("libc++abi.a").is_file() {
        println!("cargo:rustc-link-lib=static=c++abi");
    }
}
