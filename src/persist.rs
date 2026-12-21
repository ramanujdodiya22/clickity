//! The chosen sound-pack locations, remembered between runs.
//!
//! Quitting Clickity (window closed, tray/menu "Quit") never clears them:
//! the next launch reloads the same packs. Only choosing a new pack
//! overwrites a file, and only after that pack loaded successfully.
//! The file names match what the macOS/Linux launchers already used.

use std::path::{Path, PathBuf};

const PACK_FILE: &str = "pack-path";
const MOUSE_PACK_FILE: &str = "mouse-pack-path";

/// Per-user config directory for Clickity on this platform.
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
            .map(|d| d.join("Clickity"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(PathBuf::from).map(|d| {
            d.join("Library")
                .join("Application Support")
                .join("Clickity")
        })
    }
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .map(|d| d.join("clickity"))
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

fn read_path(file: &str) -> Option<PathBuf> {
    let text = std::fs::read_to_string(config_dir()?.join(file)).ok()?;
    let path = PathBuf::from(text.trim());
    (!path.as_os_str().is_empty() && path.is_file()).then_some(path)
}

fn write_path(file: &str, path: &Path) {
    let Some(dir) = config_dir() else { return };
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(dir.join(file), path.as_os_str().as_encoded_bytes());
    }
}

/// The keyboard (or mouse-only) pack chosen in an earlier run, if the file
/// it points at is still there.
pub fn keyboard_pack() -> Option<PathBuf> {
    read_path(PACK_FILE)
}

pub fn mouse_pack() -> Option<PathBuf> {
    read_path(MOUSE_PACK_FILE)
}

/// Remember a pack that just loaded. Call only on success, so a bad zip can
/// never replace the pack that worked.
pub fn remember_keyboard(path: &Path) {
    write_path(PACK_FILE, path);
}

pub fn remember_mouse(path: &Path) {
    write_path(MOUSE_PACK_FILE, path);
}

/// Remembers that keyboard (or mouse) sounds were turned off: the file stays,
/// empty, so a later launch knows a choice was made.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn forget(mouse: bool) {
    let Some(dir) = config_dir() else { return };
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(dir.join(if mouse { MOUSE_PACK_FILE } else { PACK_FILE }), "");
    }
}

/// True once any pack was chosen or turned off, in this run or an earlier one.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn has_choice() -> bool {
    config_dir().is_some_and(|d| d.join(PACK_FILE).exists() || d.join(MOUSE_PACK_FILE).exists())
}

/// A saved setting's text, or None if it was never saved.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn setting(name: &str) -> Option<String> {
    std::fs::read_to_string(config_dir()?.join(name)).ok()
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn save_setting(name: &str, value: &str) {
    let Some(dir) = config_dir() else { return };
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(dir.join(name), value);
    }
}

/// Where imported and downloaded packs are kept, created on first use.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn user_packs_dir() -> Option<PathBuf> {
    let dir = config_dir()?.join("packs");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}
