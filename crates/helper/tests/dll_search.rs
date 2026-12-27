//! The built `diskmate-helper.exe` searches only System32 for the DLLs it
//! imports (`/DEPENDENTLOADFLAG:0x800`, set in `build.rs`).

#![cfg(all(windows, target_env = "msvc"))]

/// LOAD_LIBRARY_SEARCH_SYSTEM32.
const SEARCH_SYSTEM32: u16 = 0x800;

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().unwrap())
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

/// `DependentLoadFlags` from the PE load configuration of a 64-bit exe.
fn dependent_load_flags(exe: &[u8]) -> u16 {
    let pe = u32_at(exe, 0x3c) as usize;
    assert_eq!(&exe[pe..pe + 4], b"PE\0\0");
    let coff = pe + 4;
    let sections = u16_at(exe, coff + 2) as usize;
    let optional_size = u16_at(exe, coff + 16) as usize;
    let optional = coff + 20;
    assert_eq!(u16_at(exe, optional), 0x20b, "PE32+");
    // Data directory 10: load configuration.
    let dir = optional + 112 + 10 * 8;
    let rva = u32_at(exe, dir) as usize;
    assert!(rva != 0, "no load configuration");
    // RVA to file offset through the section table.
    let table = optional + optional_size;
    let offset = (0..sections)
        .map(|i| table + i * 40)
        .find_map(|s| {
            let size = u32_at(exe, s + 8) as usize;
            let va = u32_at(exe, s + 12) as usize;
            let raw = u32_at(exe, s + 20) as usize;
            rva.checked_sub(va).filter(|d| *d < size).map(|d| d + raw)
        })
        .expect("load configuration inside a section");
    let config_size = u32_at(exe, offset) as usize;
    // IMAGE_LOAD_CONFIG_DIRECTORY64.DependentLoadFlags is at offset 78.
    assert!(
        config_size >= 80,
        "load configuration too old: {config_size}"
    );
    u16_at(exe, offset + 78)
}

#[test]
fn imported_dlls_load_only_from_system32() {
    let exe = std::fs::read(env!("CARGO_BIN_EXE_diskmate-helper")).unwrap();
    assert_eq!(dependent_load_flags(&exe), SEARCH_SYSTEM32);
}
