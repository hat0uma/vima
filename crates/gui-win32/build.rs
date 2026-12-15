//! MSVC: delay-load the heavy system DLLs `vima.exe` imports directly, so the
//! loader maps and binds them on first use (mostly on the GPU, font and UI
//! work that runs after Neovim is spawned) instead of before `main` (NFR-4).
//!
//! Only DLLs that appear in `vima.exe`'s import table belong here; any other
//! makes link.exe warn LNK4199. `dxgi.dll` is reached through `d3d11.dll`,
//! and kernel32/user32/the CRT are needed at once anyway. Check with
//! `dumpbin /imports target\release\vima.exe` after changing dependencies.
use std::env;

const DELAY_LOADED: &[&str] = &[
    "d3d11.dll",
    "d2d1.dll",
    "dcomp.dll",
    "dwrite.dll",
    "ole32.dll",
    "oleaut32.dll",
    "imm32.dll",
    "ws2_32.dll",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let windows = env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    let msvc = env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc");
    if !(windows && msvc) {
        return;
    }
    // Only the `vima` binary: unit-test executables import a different set.
    for dll in DELAY_LOADED {
        println!("cargo:rustc-link-arg-bin=vima=/DELAYLOAD:{dll}");
    }
    println!("cargo:rustc-link-arg-bin=vima=delayimp.lib");
}
