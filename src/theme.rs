//! Light and dark colours. The code draws with the dark palette, `adapt` turns
//! each colour into its light counterpart.

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::System::Registry::HKEY_CURRENT_USER;

use crate::system::read_dword;

static LIGHT: AtomicBool = AtomicBool::new(false);
static MICA: AtomicBool = AtomicBool::new(true);

/// Reads the app theme of Windows, `TASKRS_THEME=light|dark` overrides it.
pub fn refresh() {
    let light = match std::env::var("TASKRS_THEME") {
        Ok(forced) => forced == "light",
        Err(_) => {
            let path = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";
            read_dword(HKEY_CURRENT_USER, path, "AppsUseLightTheme") == Some(1)
        }
    };
    LIGHT.store(light, Ordering::Relaxed);
}

pub fn light() -> bool {
    LIGHT.load(Ordering::Relaxed)
}

/// Windows 10 has no Mica, the window then paints its own background.
pub fn no_mica() {
    MICA.store(false, Ordering::Relaxed);
}

/// What lies under everything else.
pub fn backdrop() -> u32 {
    match (MICA.load(Ordering::Relaxed), light()) {
        (true, _) => 0,
        (false, true) => 0xFFF3F3F3,
        (false, false) => 0xFF202020,
    }
}

pub fn adapt(argb: u32) -> u32 {
    if !light() {
        return argb;
    }
    match argb {
        // Text, from strongest to disabled.
        0xFFFF_FFFF => 0xFF1B1B1B,
        0xFFC8_C8C8 => 0xFF5D5D5D,
        0xFF8A_8A8A | 0xFF7A_7A7A => 0xFF9B9B9B,
        // Lines and surfaces.
        0xFF2D_2D2D | 0xFF40_4040 => 0xFFE5E5E5,
        0xFF20_2020 => 0xFFEAEAEA,
        0xFF2C_2C2C | 0xFF19_1919 => 0xFFF9F9F9,
        0x3800_0000 => 0x80FFFFFF,
        0x2600_0000 | 0x2000_0000 => 0x14000000,
        // The tick on an accent square.
        0xFF00_0000 => 0xFFFFFFFF,
        // White veils become black ones.
        veil if veil & 0x00FF_FFFF == 0x00FF_FFFF => veil & 0xFF00_0000,
        other => other,
    }
}
