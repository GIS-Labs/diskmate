//! Link options for `diskmate-helper.exe`.

fn main() {
    // DLLs the exe imports are loaded before `main` runs, so
    // `SetDefaultDllDirectories` cannot restrict them. This flag
    // (LOAD_LIBRARY_SEARCH_SYSTEM32) makes the loader search only System32
    // for them, never the helper's own, possibly user-writable, folder.
    // Supported by the MSVC linker only.
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if windows && msvc {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
}
