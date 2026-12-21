use crate::{keys, pack};
use std::path::PathBuf;

/// Loads every zip in $PACKS (real Mechvibes packs) and checks common keys.
#[test]
fn real_packs_load() {
    let Some(dir) = std::env::var_os("PACKS") else {
        return;
    };
    let mut count = 0;
    for e in std::fs::read_dir(PathBuf::from(dir)).unwrap().flatten() {
        let p = pack::load(&e.path()).unwrap_or_else(|x| panic!("{:?}: {x}", e.path()));
        for n in ["KeyA", "Space", "Enter", "Backspace", "ArrowUp"] {
            let c = p
                .pick(keys::from_name(n).unwrap(), true, 1)
                .unwrap_or_else(|| panic!("{:?} {n}", e.path()));
            assert!(
                p.clips[c as usize].data.iter().any(|s| *s != 0),
                "{:?} {n} is silent",
                e.path()
            );
        }
        println!(
            "{:<28} keys {:3} clips {:3} pcm {:5} KB",
            e.file_name().to_string_lossy(),
            p.defined_keys(),
            p.clips.len(),
            p.pcm_bytes() / 1024
        );
        count += 1;
    }
    assert!(count > 0);
}

#[test]
fn key_codes_agree() {
    for (code, name) in [
        (30, "KeyA"),
        (57, "Space"),
        (3612, "NumpadEnter"),
        (57416, "ArrowUp"),
        (61000, "ArrowUp"),
        (3675, "MetaLeft"),
        (87, "F11"),
    ] {
        assert_eq!(keys::from_iohook(code), keys::from_name(name), "{name}");
    }
}

#[cfg(windows)]
#[test]
fn release_versions_compare() {
    use crate::win::{is_newer, parse_release_json};
    assert!(is_newer("1.0.1", "1.0.0"));
    assert!(is_newer("2", "1.9.9"));
    assert!(is_newer("1.10.0", "1.9.0"));
    assert!(!is_newer("1.0.0", "1.0.0"));
    assert!(!is_newer("0.9.9", "1.0.0"));
    let body = r#"{"tag_name":"v1.2.3","html_url":"https://example.com/r"}"#;
    assert_eq!(
        parse_release_json(body),
        Some(("1.2.3".into(), "https://example.com/r".into()))
    );
    assert_eq!(parse_release_json("{}"), None);
}

#[cfg(windows)]
#[test]
fn pack_catalog_keeps_only_safe_zips() {
    use crate::win::parse_catalog;
    let body = r#"[
        {"name":"Creamy-Thock.zip","download_url":"https://raw.example/Creamy-Thock.zip"},
        {"name":"clickity-icon.ico","download_url":"https://raw.example/clickity-icon.ico"},
        {"name":"..\\evil.zip","download_url":"https://raw.example/evil.zip"},
        {"name":"plain.zip","download_url":"http://raw.example/plain.zip"},
        {"name":"folder","download_url":null}
    ]"#;
    assert_eq!(
        parse_catalog(body),
        vec![(
            "Creamy-Thock.zip".to_string(),
            "https://raw.example/Creamy-Thock.zip".to_string()
        )]
    );
    assert!(parse_catalog("{\"message\":\"Not Found\"}").is_empty());
}

#[cfg(windows)]
#[test]
fn stats_days_count_from_1970() {
    use crate::win::day_number;
    assert_eq!(day_number("1970-01-01"), Some(0));
    assert_eq!(day_number("2000-03-01"), Some(11_017));
    assert_eq!(day_number("2026-12-21").zip(day_number("2026-12-14")).map(|(a, b)| a - b), Some(7));
    assert_eq!(day_number("not a date"), None);
}

/// Keyboard packs and mouse packs are told apart from config alone.
#[test]
fn pack_kinds_split_keyboard_and_mouse() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets");
    assert_eq!(pack::kinds(&dir.join("G-PRO-Mouse.zip")).map(|k| k.1), Ok(true));
    assert_eq!(pack::kinds(&dir.join("Creamy-Thock.zip")).map(|k| k.0), Ok(true));
}

#[cfg(windows)]
#[test]
fn checked_ago_reads() {
    use crate::ui::checked_ago;
    assert_eq!(checked_ago(100, 130), "just now");
    assert_eq!(checked_ago(100, 160), "1 minute ago");
    assert_eq!(checked_ago(100, 100 + 5 * 60), "5 minutes ago");
    assert_eq!(checked_ago(100, 100 + 7 * 3600), "7 hours ago");
    assert_eq!(checked_ago(100, 100 + 3 * 86_400), "3 days ago");
}

#[test]
fn mouse_packs_load_and_pick() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets");
    let gpro = pack::load(&dir.join("G-PRO-Mouse.zip")).unwrap();
    assert!(gpro.pick(crate::keys::MOUSE_LEFT, true, 0).is_some());
    assert!(gpro.pick(crate::keys::MOUSE_RIGHT, true, 0).is_some());
    assert!(gpro.pick(crate::keys::MOUSE_MIDDLE, true, 0).is_some());
    assert!(gpro.pick(crate::keys::MOUSE_WHEEL_UP, true, 0).is_some());
    assert!(gpro.pick(crate::keys::MOUSE_WHEEL_DOWN, true, 0).is_some());
    assert!(
        gpro.pick(crate::keys::MOUSE_LEFT, false, 0).is_none(),
        "no release sound in this pack"
    );
    assert!(
        gpro.pick(30, true, 0).is_none(),
        "mouse pack: keyboard stays silent"
    );
    let soft = pack::load(&dir.join("soft-click.zip")).unwrap();
    assert!(soft.pick(crate::keys::MOUSE_MIDDLE, true, 0).is_some());
    assert!(gpro.defines_mouse() && !gpro.defines_keyboard());
    assert_eq!(keys::from_name("MouseWheelUp"), Some(keys::MOUSE_WHEEL_UP));
    assert_eq!(
        keys::from_name("MouseWheelDown"),
        Some(keys::MOUSE_WHEEL_DOWN)
    );
    let kb = pack::load(&dir.join("Creamy-Thock.zip")).unwrap();
    assert!(kb.defines_keyboard() && !kb.defines_mouse());
    assert!(
        kb.pick(crate::keys::MOUSE_LEFT, true, 0).is_none(),
        "keyboard pack: clicks stay silent"
    );
    assert!(kb.pick(30, true, 0).is_some(), "KeyA still sounds");
}

#[test]
fn bad_input_is_an_error() {
    let f = std::env::temp_dir().join("keythock-bad.zip");
    std::fs::write(&f, b"not a zip").unwrap();
    assert!(pack::load(&f).is_err());
}
