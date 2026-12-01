//! Conditionally links prebuilt Android FEXCore (`libFEXCore.a`) and
//! `libvixemu_fex_shim.a` when `VICTORY_FEXCORE_DIR` is provided.
//!
//! When `VICTORY_FEXCORE_DIR` is unset (the default for CI and Windows builds),
//! `victory-guest` compiles cleanly using `StubFexBackend`.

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

    println!("cargo:rustc-cfg=victory_fexcore");
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=static=vixemu_fex_shim");
    println!("cargo:rustc-link-lib=static=FEXCore");
    for optional in ["vixl", "fmt", "xxhash", "Common"] {
        if dir.join(format!("lib{optional}.a")).is_file() {
            println!("cargo:rustc-link-lib=static={optional}");
        }
    }
    // FEXCore was built with ANDROID_STL=c++_static; link libc++ statically so
    // libvictory_android.so does not fail dlopen looking for libc++_shared.so.
    println!("cargo:rustc-link-lib=static=c++_static");
    println!("cargo:rustc-link-lib=static=c++abi");
}
