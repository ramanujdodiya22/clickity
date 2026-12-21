//! The Clickity window, in the style of Wisp's Settings: a dark paper
//! gradient, a sidebar, huge lowercase Display headings and quiet rows.
//! Typography follows Wisp exactly: Segoe UI Variable Display (Black) for
//! headings and the wordmark, Segoe UI Variable Text (Medium/Regular) for
//! rows. Drawn with plain GDI. It only exists while open, and repaints
//! only when Windows asks.

use std::ffi::{c_void, OsString};
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_DOWN, VK_ESCAPE,
    VK_RETURN, VK_SPACE, VK_UP,
};
use windows_sys::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::win::{
    wide, WM_BROWSE_PACKS, WM_CHECK_UPDATE, WM_CHOOSE, WM_CHOOSE_APP_PACKS, WM_CHOOSE_MOUSE,
    WM_CHOOSE_MUTED_APPS, WM_DOWNLOAD_UPDATE, WM_DROP_HOVER, WM_DROP_PICK, WM_IMPORT,
    WM_MOUSE_VOLUME, WM_TOGGLE_AUTO_UPDATE, WM_TOGGLE_MUTE, WM_TOGGLE_PITCH, WM_TOGGLE_RELEASE,
    WM_TOGGLE_STARTUP, WM_VOLUME,
};

const CLASS: &str = "clickity-ui";
// Window and layout in 96-DPI units, matching Wisp's Settings geometry.
const W: i32 = 920;
const H: i32 = 800;
const SIDEBAR: i32 = 184;
const INSET: i32 = 48;
const GROUP: i32 = 108;
const HEADER: i32 = 124;
const MAIN: i32 = SIDEBAR + INSET; // 232: headings and section labels
const CONTENT: i32 = MAIN + GROUP; // 340: row text starts here
const RIGHT: i32 = W - INSET; // 872
const NAV_TOP: i32 = 140;

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}
// Wisp's dark settings palette (theme.rs Palette::settings, dark).
const BACKGROUND: u32 = rgb(0x15, 0x15, 0x14);
const TILE: u32 = rgb(0x26, 0x26, 0x24);
const CHIP_LINE: u32 = rgb(0x30, 0x30, 0x2D);
const DIVIDER: u32 = rgb(0x28, 0x28, 0x26); // white at 18/255 over the paper
const TRACK_OFF: u32 = rgb(0x34, 0x34, 0x31);
const TEXT: u32 = rgb(0xEF, 0xEE, 0xEA);
const SUBTEXT: u32 = rgb(0xA3, 0xA2, 0x9D);
const PLACEHOLDER: u32 = rgb(0x5F, 0x5E, 0x5A);
const KNOB_METAL: u32 = rgb(0xE8, 0xE8, 0xE4);
const FALLBACK_ACCENT: u32 = rgb(0xB9, 0xA2, 0xDA); // Wisp's dark fallback

const DISPLAY_FACE: &str = "Segoe UI Variable Display";
const TEXT_FACE: &str = "Segoe UI Variable Text";

const VERSION: &str = env!("CARGO_PKG_VERSION");
const PAGES: [&str; 4] = ["general", "sound", "apps", "stats"];
const PAGE_SOUND: usize = 1;
const PAGE_APPS: usize = 2;
const PAGE_STATS: usize = 3;
const STATS_TIMER: usize = 1;
const HOVER_FILL: u32 = rgb(0x30, 0x30, 0x2C); // chips and drop-down rows

// Hit codes. (Minimize/close are the native caption buttons now.)
const HIT_NAV: i32 = 10; // + page index
const HIT_CHOOSE: i32 = 20;
const HIT_MUTE: i32 = 22;
const HIT_STARTUP: i32 = 23;
const HIT_SLIDER: i32 = 25;
const HIT_AUTOUPDATE: i32 = 26;
const HIT_UPDATE_STATUS: i32 = 27;
const HIT_CHOOSE_MOUSE: i32 = 28;
const HIT_MOUSE_SLIDER: i32 = 29;
const HIT_PITCH: i32 = 30;
const HIT_RELEASE: i32 = 31;
const HIT_BROWSE: i32 = 32;
const HIT_MUTED_APPS: i32 = 33;
const HIT_APP_PACKS: i32 = 34;

// Slider ids.
const SLIDE_KB: u8 = 0;
const SLIDE_MOUSE: u8 = 1;

// Update-check states shown on the general page.
const UPD_IDLE: u8 = 0;
const UPD_CHECKING: u8 = 1;
const UPD_AVAILABLE: u8 = 3;
const UPD_FAILED: u8 = 4;

#[derive(Clone, PartialEq)]
enum Control {
    Toggle(bool),
    Chip(String),
    Slider(u8),
    Value(String),
}

struct Placed {
    top: i32,
    bottom: i32,
    label: String,
    hint: String,
    subhint: String,
    control: Control,
    divider: bool,
    section: Option<&'static str>,
}

static mut WINDOW: HWND = null_mut();
static mut OWNER: HWND = null_mut();
static mut PACK_NAME: String = String::new();
static mut PACK_PATH: String = String::new();
static mut MOUSE_PACK_NAME: String = String::new();
static mut MOUSE_PACK_PATH: String = String::new();
static mut PAGE: usize = 0;
static mut PAGE_ACCENT: u32 = FALLBACK_ACCENT;
static mut MUTED_ON: bool = false;
static mut STARTUP_ON: bool = false;
static mut AUTO_UPDATE_ON: bool = true;
static mut UPDATE_STATE: u8 = UPD_IDLE;
static mut UPDATE_VERSION: String = String::new();
static mut UPDATE_URL: String = String::new();
static mut LAST_CHECK: u64 = 0;
static mut VOL: u32 = 70;
static mut MOUSE_VOL: u32 = 70;
static mut PITCH_ON: bool = false;
static mut RELEASE_ON: bool = false;
static mut HOTKEY_ON: bool = false;
static mut MUTED_APPS: String = String::new();
static mut APP_PACKS: String = String::new();
static mut BROWSE_STATUS: String = String::new();
static mut HOVER: i32 = -1;
static mut DRAGGING_SLIDER: bool = false;
static mut DRAG_WHICH: u8 = SLIDE_KB;
static mut DPI: i32 = 96;
static mut PAPER_BITMAP: HBITMAP = null_mut();

/// Settings owned by the tray side, shown in the window.
pub struct Settings {
    pub muted: bool,
    pub startup: bool,
    pub volume: u32,
    pub mouse_volume: u32,
    pub auto_update: bool,
    pub last_check: u64,
    pub pitch: bool,
    pub release: bool,
    pub hotkey: bool,
    pub muted_apps: String,
    pub app_packs: String,
}

/// Typing numbers for the stats page.
#[derive(Default)]
pub struct Stats {
    pub today: u32,
    pub wpm: u32,
    pub week: u32,
    pub best: u32,
    pub best_day: String,
    pub total: u64,
}

unsafe fn s(v: i32) -> i32 {
    v * DPI / 96
}

unsafe fn rect(a: [i32; 4]) -> RECT {
    RECT {
        left: s(a[0]),
        top: s(a[1]),
        right: s(a[2]),
        bottom: s(a[3]),
    }
}

/// 12345 reads "12,345".
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The Windows accent, AccentLight2, exactly as Wisp reads it for the dark
/// theme; its own fallback when the registry has none to give.
unsafe fn system_accent() -> u32 {
    let mut shades = [0u8; 32];
    let mut size = shades.len() as u32;
    if RegGetValueW(
        HKEY_CURRENT_USER,
        wide("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent").as_ptr(),
        wide("AccentPalette").as_ptr(),
        RRF_RT_REG_BINARY,
        null_mut(),
        shades.as_mut_ptr().cast(),
        &mut size,
    ) == ERROR_SUCCESS
    {
        let at = 4; // AccentLight2 for the dark theme
        if shades.len() >= at + 3 {
            return rgb(shades[at], shades[at + 1], shades[at + 2]);
        }
    }
    FALLBACK_ACCENT
}

unsafe fn panel(dc: HDC, area: [i32; 4], fill: u32, border: u32, radius: i32) {
    let brush = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, s(1).max(1), border);
    let (old_brush, old_pen) = (SelectObject(dc, brush), SelectObject(dc, pen));
    let r = rect(area);
    RoundRect(dc, r.left, r.top, r.right, r.bottom, s(radius), s(radius));
    SelectObject(dc, old_brush);
    SelectObject(dc, old_pen);
    DeleteObject(brush);
    DeleteObject(pen);
}

unsafe fn disc(dc: HDC, cx: i32, cy: i32, radius: i32, fill: u32) {
    let brush = CreateSolidBrush(fill);
    let pen = CreatePen(PS_NULL, 0, fill);
    let (old_brush, old_pen) = (SelectObject(dc, brush), SelectObject(dc, pen));
    Ellipse(
        dc,
        s(cx - radius),
        s(cy - radius),
        s(cx + radius),
        s(cy + radius),
    );
    SelectObject(dc, old_brush);
    SelectObject(dc, old_pen);
    DeleteObject(brush);
    DeleteObject(pen);
}

unsafe fn line(dc: HDC, color: u32, width: i32, from: (i32, i32), to: (i32, i32)) {
    let pen = CreatePen(PS_SOLID, s(width).max(1), color);
    let old = SelectObject(dc, pen);
    MoveToEx(dc, s(from.0), s(from.1), null_mut());
    LineTo(dc, s(to.0), s(to.1));
    SelectObject(dc, old);
    DeleteObject(pen);
}

// A drawing helper: the nine parameters are all distinct parts of one text run.
#[allow(clippy::too_many_arguments)]
unsafe fn text(
    dc: HDC,
    value: &str,
    area: [i32; 4],
    face: &str,
    size: i32,
    weight: i32,
    tracking: i32,
    color: u32,
    align: u32,
) {
    let font = CreateFontW(
        -s(size),
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        1,
        0,
        0,
        5,
        0,
        wide(face).as_ptr(),
    );
    let old = SelectObject(dc, font);
    SetTextColor(dc, color);
    if tracking != 0 {
        SetTextCharacterExtra(dc, s(tracking));
    }
    let mut r = rect(area);
    let value = wide(value);
    DrawTextW(
        dc,
        value.as_ptr(),
        -1,
        &mut r,
        align | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
    if tracking != 0 {
        SetTextCharacterExtra(dc, 0);
    }
    SelectObject(dc, old);
    DeleteObject(font);
}

/// Headings and the wordmark: Display Black with Wisp's tight tracking.
unsafe fn display(dc: HDC, value: &str, area: [i32; 4], size: i32, tracking: i32, align: u32) {
    text(
        dc,
        value,
        area,
        DISPLAY_FACE,
        size,
        900,
        tracking,
        TEXT,
        align,
    );
}

/// Row titles: Text Medium.
unsafe fn body(dc: HDC, value: &str, area: [i32; 4], color: u32, align: u32) {
    text(dc, value, area, TEXT_FACE, 15, 500, 0, color, align);
}

/// Hints, chips and values: Text Regular.
unsafe fn small(dc: HDC, value: &str, area: [i32; 4], color: u32, align: u32) {
    text(dc, value, area, TEXT_FACE, 13, 400, 0, color, align);
}

/// Renders Wisp's dark paper once: a radial wash from #1D1D1B through
/// #151514 to #101010, centred near the top left.
unsafe fn make_paper(w: i32, h: i32) -> HBITMAP {
    let mut info: BITMAPINFO = std::mem::zeroed();
    info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = w;
    info.bmiHeader.biHeight = -h; // top-down
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB;

    let mut bits: *mut c_void = null_mut();
    let bitmap = CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    if bitmap.is_null() || bits.is_null() {
        return bitmap;
    }
    let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);
    let (wf, hf) = (w as f32, h as f32);
    let (cx, cy) = (wf * 0.28, hf * 0.18);
    let (rx, ry) = (wf * 1.2, hf * 0.9);
    const STOPS: [(f32, (f32, f32, f32)); 3] = [
        (0.0, (0x1D as f32, 0x1D as f32, 0x1B as f32)),
        (0.55, (0x15 as f32, 0x15 as f32, 0x14 as f32)),
        (1.0, (0x10 as f32, 0x10 as f32, 0x10 as f32)),
    ];
    for y in 0..h {
        for x in 0..w {
            let dx = (x as f32 + 0.5 - cx) / rx;
            let dy = (y as f32 + 0.5 - cy) / ry;
            let d = (dx * dx + dy * dy).sqrt();
            let (r, g, b) = if d <= 0.55 {
                let (a, (ar, ag, ab)) = STOPS[0];
                let (bnd, (br, bg, bb)) = STOPS[1];
                let p = ((d - a) / (bnd - a)).clamp(0.0, 1.0);
                (ar + (br - ar) * p, ag + (bg - ag) * p, ab + (bb - ab) * p)
            } else {
                let (bnd, (br, bg, bb)) = STOPS[1];
                let (end, (er, eg, eb)) = STOPS[2];
                let p = ((d - bnd) / (end - bnd)).clamp(0.0, 1.0);
                (br + (er - br) * p, bg + (eg - bg) * p, bb + (eb - bb) * p)
            };
            pixels[(y * w + x) as usize] = ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
        }
    }
    bitmap
}

struct Spec {
    section: Option<&'static str>,
    label: String,
    hint: String,
    subhint: String,
    control: Control,
}

impl Spec {
    fn new(
        section: Option<&'static str>,
        label: &str,
        hint: impl Into<String>,
        control: Control,
    ) -> Self {
        Spec {
            section,
            label: label.into(),
            hint: hint.into(),
            subhint: String::new(),
            control,
        }
    }
}

unsafe fn update_hint() -> String {
    let last = *std::ptr::addr_of!(LAST_CHECK);
    match *std::ptr::addr_of!(UPDATE_STATE) {
        s if s == UPD_CHECKING => "Checking GitHub releases…".into(),
        s if s == UPD_AVAILABLE => format!(
            "Clickity {} is available.",
            *std::ptr::addr_of!(UPDATE_VERSION)
        ),
        s if s == UPD_FAILED => "Couldn't check for updates.".into(),
        _ if last == 0 => "Not checked yet.".into(),
        _ => format!("Up to date. Checked {}.", checked_ago(last, now_unix())),
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// "just now", "5 minutes ago", "7 hours ago", "3 days ago".
pub(crate) fn checked_ago(last: u64, now: u64) -> String {
    let ago = now.saturating_sub(last);
    if ago < 60 {
        "just now".into()
    } else if ago < 3600 {
        let m = ago / 60;
        if m == 1 {
            "1 minute ago".into()
        } else {
            format!("{m} minutes ago")
        }
    } else if ago < 86_400 {
        let h = ago / 3600;
        if h == 1 {
            "1 hour ago".into()
        } else {
            format!("{h} hours ago")
        }
    } else {
        let d = ago / 86_400;
        if d == 1 {
            "1 day ago".into()
        } else {
            format!("{d} days ago")
        }
    }
}

unsafe fn specs() -> Vec<Spec> {
    match *std::ptr::addr_of!(PAGE) {
        PAGE_SOUND => sound_specs(),
        PAGE_APPS => apps_specs(),
        PAGE_STATS => stats_specs(),
        _ => general_specs(),
    }
}

unsafe fn general_specs() -> Vec<Spec> {
    let pack_path = &*std::ptr::addr_of!(PACK_PATH);
    let pack_name = &*std::ptr::addr_of!(PACK_NAME);
    let mouse_pack_path = &*std::ptr::addr_of!(MOUSE_PACK_PATH);
    let mouse_pack_name = &*std::ptr::addr_of!(MOUSE_PACK_NAME);
    // Each pack's name on the hint line, its full location below it.
    let pack_hint = if pack_name.is_empty() {
        "No keyboard pack loaded."
    } else {
        pack_name.as_str()
    };
    let mouse_hint = if mouse_pack_name.is_empty() {
        "No mouse pack loaded."
    } else {
        mouse_pack_name.as_str()
    };
    let browse_status = &*std::ptr::addr_of!(BROWSE_STATUS);
    let browse_hint = if browse_status.is_empty() {
        "Download packs from GitHub, or drop a .zip on this window."
    } else {
        browse_status.as_str()
    };
    let mute_hint = if *std::ptr::addr_of!(HOTKEY_ON) {
        "Silence key sounds. Ctrl+Alt+M toggles it from anywhere."
    } else {
        "Silence key sounds without unloading the pack."
    };
    let update_button = match *std::ptr::addr_of!(UPDATE_STATE) {
        s if s == UPD_AVAILABLE => "Download",
        s if s == UPD_CHECKING => "Checking…",
        _ => "Check again",
    };
    vec![
        Spec {
            section: Some("sound"),
            label: "Keyboard pack".into(),
            hint: pack_hint.into(),
            subhint: pack_path.clone(),
            control: Control::Chip("Choose sound".into()),
        },
        Spec {
            section: None,
            label: "Mouse pack".into(),
            hint: mouse_hint.into(),
            subhint: mouse_pack_path.clone(),
            control: Control::Chip("Choose sound".into()),
        },
        Spec::new(
            None,
            "Get more packs",
            browse_hint,
            Control::Chip("Browse".into()),
        ),
        Spec::new(
            Some("playback"),
            "Mute",
            mute_hint,
            Control::Toggle(*std::ptr::addr_of!(MUTED_ON)),
        ),
        Spec::new(
            Some("startup"),
            "Start with Windows",
            "Open Clickity when you sign in.",
            Control::Toggle(*std::ptr::addr_of!(STARTUP_ON)),
        ),
        Spec::new(
            Some("updates"),
            "Check automatically",
            "Daily, except on metered connections.",
            Control::Toggle(*std::ptr::addr_of!(AUTO_UPDATE_ON)),
        ),
        Spec::new(
            None,
            "Update status",
            update_hint(),
            Control::Chip(update_button.into()),
        ),
    ]
}

unsafe fn sound_specs() -> Vec<Spec> {
    vec![
        Spec::new(
            Some("volume"),
            "Keyboard volume",
            "How loud key presses play.",
            Control::Slider(SLIDE_KB),
        ),
        Spec::new(
            None,
            "Mouse volume",
            "How loud mouse clicks play.",
            Control::Slider(SLIDE_MOUSE),
        ),
        Spec::new(
            Some("tweaks"),
            "Pitch variation",
            "Each press plays a little higher or lower, so repeats sound natural.",
            Control::Toggle(*std::ptr::addr_of!(PITCH_ON)),
        ),
        Spec::new(
            None,
            "Release sounds",
            "Packs without key-up sounds play a soft one when you let go.",
            Control::Toggle(*std::ptr::addr_of!(RELEASE_ON)),
        ),
    ]
}

unsafe fn apps_specs() -> Vec<Spec> {
    let muted = &*std::ptr::addr_of!(MUTED_APPS);
    let packs = &*std::ptr::addr_of!(APP_PACKS);
    vec![
        Spec::new(
            Some("pause"),
            "Muted apps",
            if muted.is_empty() {
                "Sounds pause while one of these apps is in front."
            } else {
                muted.as_str()
            },
            Control::Chip("Choose apps".into()),
        ),
        Spec::new(
            Some("packs"),
            "Per-app packs",
            if packs.is_empty() {
                "Play a different keyboard pack in chosen apps."
            } else {
                packs.as_str()
            },
            Control::Chip("Set up".into()),
        ),
    ]
}

unsafe fn stats_specs() -> Vec<Spec> {
    let s = crate::win::stats();
    let best_hint = if s.best_day.is_empty() {
        "Your busiest day.".to_string()
    } else {
        format!("On {}.", s.best_day)
    };
    vec![
        Spec::new(
            Some("today"),
            "Keys pressed",
            "Since midnight.",
            Control::Value(grouped(s.today as u64)),
        ),
        Spec::new(
            None,
            "Typing speed",
            "Words per minute, over the last minute.",
            Control::Value(format!("{} wpm", s.wpm)),
        ),
        Spec::new(
            Some("history"),
            "Last 7 days",
            "Keys pressed this week.",
            Control::Value(grouped(s.week as u64)),
        ),
        Spec::new(
            None,
            "Best day",
            best_hint,
            Control::Value(grouped(s.best as u64)),
        ),
        Spec::new(
            None,
            "All time",
            "Counted on this PC only. Nothing is sent anywhere.",
            Control::Value(grouped(s.total)),
        ),
    ]
}

unsafe fn placed() -> Vec<Placed> {
    let mut y = HEADER + 12;
    let mut out = Vec::new();
    for spec in specs() {
        let section = spec.section;
        if section.is_some() && y > HEADER + 12 {
            y += 32;
        }
        let height = if !spec.subhint.is_empty() {
            96
        } else if spec.hint.is_empty() {
            54
        } else {
            72
        };
        out.push(Placed {
            top: y,
            bottom: y + height,
            label: spec.label,
            hint: spec.hint,
            subhint: spec.subhint,
            control: spec.control,
            divider: false,
            section,
        });
        y += height;
    }
    // A divider sits above every row but the first of its group.
    let mut first_in_group = true;
    for row in out.iter_mut() {
        if row.section.is_some() {
            row.divider = false;
            first_in_group = true;
        } else {
            row.divider = !first_in_group;
            first_in_group = false;
        }
    }
    out
}

const fn chip_width(text: &str) -> i32 {
    let w = (text.len() as i32) * 7 + 23;
    if w < 54 {
        54
    } else if w > 172 {
        172
    } else {
        w
    }
}

fn row_hit_code(row: &Placed) -> i32 {
    match &row.control {
        Control::Toggle(_) => match row.label.as_str() {
            "Mute" => HIT_MUTE,
            "Check automatically" => HIT_AUTOUPDATE,
            "Pitch variation" => HIT_PITCH,
            "Release sounds" => HIT_RELEASE,
            "Start with Windows" => HIT_STARTUP,
            _ => -1,
        },
        Control::Chip(_) => match row.label.as_str() {
            "Keyboard pack" => HIT_CHOOSE,
            "Mouse pack" => HIT_CHOOSE_MOUSE,
            "Update status" => HIT_UPDATE_STATUS,
            "Get more packs" => HIT_BROWSE,
            "Muted apps" => HIT_MUTED_APPS,
            "Per-app packs" => HIT_APP_PACKS,
            _ => -1,
        },
        Control::Slider(SLIDE_KB) => HIT_SLIDER,
        Control::Slider(_) => HIT_MOUSE_SLIDER,
        Control::Value(_) => -1,
    }
}

fn slider_track(_row: &Placed) -> (i32, i32) {
    let field = ((RIGHT - CONTENT) * 48 / 100).clamp(100, 202);
    (RIGHT - field + 8, RIGHT - 52)
}

unsafe fn paint(window: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let target = BeginPaint(window, &mut ps);
    let mut all: RECT = std::mem::zeroed();
    GetClientRect(window, &mut all);

    // Draw off-screen, then copy once, so nothing flickers.
    let dc = CreateCompatibleDC(target);
    let canvas = CreateCompatibleBitmap(target, all.right, all.bottom);
    let old_canvas = SelectObject(dc, canvas);
    SetBkMode(dc, TRANSPARENT as _);

    if !PAPER_BITMAP.is_null() {
        let src = CreateCompatibleDC(dc);
        let old = SelectObject(src, PAPER_BITMAP);
        BitBlt(dc, 0, 0, all.right, all.bottom, src, 0, 0, SRCCOPY);
        SelectObject(src, old);
        DeleteDC(src);
    } else {
        let background = CreateSolidBrush(BACKGROUND);
        FillRect(dc, &all, background);
        DeleteObject(background);
    }

    let hover = *std::ptr::addr_of!(HOVER);
    let page = *std::ptr::addr_of!(PAGE);

    // Sidebar: wordmark, nav, footer.
    display(dc, "clickity.", [24, 26, SIDEBAR - 24, 60], 24, -1, DT_LEFT);
    line(dc, DIVIDER, 1, (SIDEBAR, 0), (SIDEBAR, H));
    for (i, name) in PAGES.iter().enumerate() {
        let top = NAV_TOP + (i as i32) * 36;
        let area = [16, top, SIDEBAR - 8, top + 32];
        if hover == HIT_NAV + i as i32 {
            panel(dc, area, rgb(0x24, 0x24, 0x22), rgb(0x24, 0x24, 0x22), 10);
        }
        let active = i == page;
        let mid = top + 16;
        let color = if active { TEXT } else { PLACEHOLDER };
        line(
            dc,
            color,
            1,
            (24, mid),
            (24 + if active { 16 } else { 10 }, mid),
        );
        body(dc, name, [50, top, SIDEBAR - 8, top + 32], color, DT_LEFT);
    }
    small(
        dc,
        VERSION,
        [24, H - 52, SIDEBAR - 24, H - 18],
        PLACEHOLDER,
        DT_LEFT,
    );

    // Heading.
    let heading = format!("{}.", PAGES[page]);
    display(dc, &heading, [MAIN, 30, RIGHT, 118], 58, -3, DT_LEFT);

    // Rows.
    for row in placed() {
        if let Some(section) = row.section {
            small(
                dc,
                section,
                [MAIN, row.top + 4, CONTENT - 8, row.top + 34],
                PLACEHOLDER,
                DT_LEFT,
            );
        }
        if row.divider {
            line(dc, DIVIDER, 1, (CONTENT, row.top), (RIGHT, row.top));
        }
        let mid = (row.top + row.bottom) / 2;
        let label_top = if !row.subhint.is_empty() {
            row.top + 12
        } else if row.hint.is_empty() {
            mid - 10
        } else {
            mid - 22
        };
        let (control_left, hit_code) = match &row.control {
            Control::Toggle(on) => {
                let track = [RIGHT - 34, mid - 10, RIGHT, mid + 10];
                let fill = if *on { PAGE_ACCENT } else { TRACK_OFF };
                panel(dc, track, fill, fill, 20);
                let cx = if *on { RIGHT - 10 } else { RIGHT - 24 };
                disc(dc, cx, mid + 1, 8, rgb(0, 0, 0));
                disc(dc, cx, mid, 8, if *on { BACKGROUND } else { SUBTEXT });
                (track[0], row_hit_code(&row))
            }
            Control::Chip(label) => {
                let w = chip_width(label);
                let chip = [RIGHT - w, mid - 14, RIGHT, mid + 14];
                let code = row_hit_code(&row);
                let fill = if hover == code {
                    rgb(0x30, 0x30, 0x2C)
                } else {
                    TILE
                };
                panel(dc, chip, fill, CHIP_LINE, 14);
                small(dc, label, chip, TEXT, DT_CENTER);
                (chip[0], code)
            }
            Control::Slider(which) => {
                let (left, right) = slider_track(&row);
                let vol = slider_level(*which).min(200) as i32;
                let x = left + (right - left) * vol / 200;
                let mut tick = left;
                while tick <= right {
                    line(
                        dc,
                        rgb(0x46, 0x46, 0x42),
                        1,
                        (tick, mid + 7),
                        (tick, mid + 11),
                    );
                    tick += 15;
                }
                line(dc, TRACK_OFF, 2, (left, mid), (right, mid));
                line(dc, PAGE_ACCENT, 2, (left, mid), (x, mid));
                disc(dc, x, mid + 1, 8, rgb(0, 0, 0));
                disc(dc, x, mid, 8, KNOB_METAL);
                small(
                    dc,
                    &vol.to_string(),
                    [right + 4, mid - 11, RIGHT, mid + 11],
                    SUBTEXT,
                    DT_RIGHT,
                );
                (left - 8, -1)
            }
            Control::Value(value) => {
                small(
                    dc,
                    value,
                    [RIGHT - 120, mid - 11, RIGHT, mid + 11],
                    SUBTEXT,
                    DT_RIGHT,
                );
                (RIGHT - 120, -1)
            }
        };
        let _ = hit_code;
        let label_right = control_left - 12;
        body(
            dc,
            &row.label,
            [CONTENT, label_top, label_right, label_top + 20],
            TEXT,
            DT_LEFT,
        );
        if !row.hint.is_empty() {
            small(
                dc,
                &row.hint,
                [CONTENT, label_top + 20, label_right, row.bottom - 2],
                SUBTEXT,
                DT_LEFT,
            );
        }
        if !row.subhint.is_empty() {
            // Below everything else in the row, across the full content
            // width, so a long path shows in full.
            small(
                dc,
                &row.subhint,
                [CONTENT, row.bottom - 24, RIGHT, row.bottom - 4],
                SUBTEXT,
                DT_LEFT,
            );
        }
    }

    BitBlt(target, 0, 0, all.right, all.bottom, dc, 0, 0, SRCCOPY);
    SelectObject(dc, old_canvas);
    DeleteObject(canvas);
    DeleteDC(dc);
    EndPaint(window, &ps);
}

fn point(lparam: LPARAM) -> (i32, i32) {
    (
        ((lparam & 0xffff) as i16) as i32,
        (((lparam >> 16) & 0xffff) as i16) as i32,
    )
}

unsafe fn inside(area: [i32; 4], x: i32, y: i32) -> bool {
    // x/y arrive in device pixels.
    x >= s(area[0]) && x < s(area[2]) && y >= s(area[1]) && y < s(area[3])
}

unsafe fn hit(lparam: LPARAM) -> i32 {
    let (x, y) = point(lparam);
    for i in 0..PAGES.len() {
        let top = NAV_TOP + (i as i32) * 36;
        if inside([16, top, SIDEBAR - 8, top + 32], x, y) {
            return HIT_NAV + i as i32;
        }
    }
    for row in placed() {
        if inside([CONTENT, row.top, RIGHT, row.bottom], x, y) {
            return row_hit_code(&row);
        }
    }
    -1
}

unsafe fn slider_level(which: u8) -> u32 {
    if which == SLIDE_KB {
        *std::ptr::addr_of!(VOL)
    } else {
        *std::ptr::addr_of!(MOUSE_VOL)
    }
}

unsafe fn set_slider_level(which: u8, v: u32) {
    if which == SLIDE_KB {
        VOL = v;
    } else {
        MOUSE_VOL = v;
    }
}

unsafe fn slider_value_at(which: u8, x: i32) -> u32 {
    // Find that slider's row and map the device x onto 0..=200.
    for row in placed() {
        if row.control == Control::Slider(which) {
            let (left, right) = slider_track(&row);
            let lx = s(left);
            let rx = s(right);
            if rx <= lx {
                return slider_level(which);
            }
            let v = (x - lx) * 200 / (rx - lx);
            return v.clamp(0, 200) as u32;
        }
    }
    slider_level(which)
}

unsafe fn set_hover(code: i32, window: HWND) {
    if *std::ptr::addr_of!(HOVER) != code {
        HOVER = code;
        InvalidateRect(window, null(), 0);
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => paint(window),
        WM_ERASEBKGND => return 1, // we paint everything ourselves
        WM_MOUSEMOVE => {
            if DRAGGING_SLIDER {
                let which = *std::ptr::addr_of!(DRAG_WHICH);
                set_slider_level(which, slider_value_at(which, point(lparam).0));
                InvalidateRect(window, null(), 0);
            } else {
                set_hover(hit(lparam), window);
            }
        }
        WM_LBUTTONDOWN => {
            let (x, y) = point(lparam);
            // Slider rows start a drag.
            let mut slider = None;
            for row in placed() {
                if let Control::Slider(which) = row.control {
                    if inside([CONTENT, row.top, RIGHT, row.bottom], x, y) {
                        slider = Some(which);
                    }
                }
            }
            if let Some(which) = slider {
                DRAGGING_SLIDER = true;
                DRAG_WHICH = which;
                set_slider_level(which, slider_value_at(which, x));
                SetCapture(window);
                InvalidateRect(window, null(), 0);
            }
        }
        WM_LBUTTONUP => {
            if DRAGGING_SLIDER {
                DRAGGING_SLIDER = false;
                ReleaseCapture();
                let which = *std::ptr::addr_of!(DRAG_WHICH);
                let message = if which == SLIDE_KB {
                    WM_VOLUME
                } else {
                    WM_MOUSE_VOLUME
                };
                PostMessageW(OWNER, message, slider_level(which) as WPARAM, 0);
                return 0;
            }
            match hit(lparam) {
                code if code >= HIT_NAV && code < HIT_NAV + PAGES.len() as i32 => {
                    PAGE = (code - HIT_NAV) as usize;
                    InvalidateRect(window, null(), 0);
                }
                HIT_CHOOSE => {
                    PostMessageW(OWNER, WM_CHOOSE, 0, 0);
                }
                HIT_CHOOSE_MOUSE => {
                    PostMessageW(OWNER, WM_CHOOSE_MOUSE, 0, 0);
                }
                HIT_BROWSE => {
                    PostMessageW(OWNER, WM_BROWSE_PACKS, 0, 0);
                }
                HIT_MUTED_APPS => {
                    PostMessageW(OWNER, WM_CHOOSE_MUTED_APPS, 0, 0);
                }
                HIT_APP_PACKS => {
                    PostMessageW(OWNER, WM_CHOOSE_APP_PACKS, 0, 0);
                }
                HIT_PITCH => {
                    PostMessageW(OWNER, WM_TOGGLE_PITCH, 0, 0);
                }
                HIT_RELEASE => {
                    PostMessageW(OWNER, WM_TOGGLE_RELEASE, 0, 0);
                }
                HIT_MUTE => {
                    PostMessageW(OWNER, WM_TOGGLE_MUTE, 0, 0);
                }
                HIT_STARTUP => {
                    PostMessageW(OWNER, WM_TOGGLE_STARTUP, 0, 0);
                }
                HIT_AUTOUPDATE => {
                    PostMessageW(OWNER, WM_TOGGLE_AUTO_UPDATE, 0, 0);
                }
                HIT_UPDATE_STATUS => {
                    if *std::ptr::addr_of!(UPDATE_STATE) == UPD_AVAILABLE {
                        // The tray owner downloads the installer itself and
                        // silently installs it; nothing to do in a browser.
                        PostMessageW(OWNER, WM_DOWNLOAD_UPDATE, 0, 0);
                    } else if *std::ptr::addr_of!(UPDATE_STATE) != UPD_CHECKING {
                        PostMessageW(OWNER, WM_CHECK_UPDATE, 0, 0);
                    }
                }
                _ => {}
            }
        }
        // Zips dropped on the window are added to the user's packs.
        WM_DROPFILES => {
            let drop = wparam as HDROP;
            let count = DragQueryFileW(drop, u32::MAX, null_mut(), 0);
            let mut paths = Vec::new();
            for i in 0..count {
                let len = DragQueryFileW(drop, i, null_mut(), 0);
                let mut buf = vec![0u16; len as usize + 1];
                let got = DragQueryFileW(drop, i, buf.as_mut_ptr(), buf.len() as u32);
                paths.push(PathBuf::from(OsString::from_wide(&buf[..got as usize])));
            }
            DragFinish(drop);
            PostMessageW(
                OWNER,
                WM_IMPORT,
                0,
                Box::into_raw(Box::new(paths)) as LPARAM,
            );
        }
        // The stats page shows live numbers while it is open.
        WM_TIMER if wparam == STATS_TIMER => {
            if *std::ptr::addr_of!(PAGE) == PAGE_STATS {
                InvalidateRect(window, null(), 0);
            }
        }
        WM_SETCURSOR if (lparam & 0xffff) as u32 == HTCLIENT => {
            let mut p = POINT { x: 0, y: 0 };
            GetCursorPos(&mut p);
            ScreenToClient(window, &mut p);
            let packed = (p.x as u16 as isize) | ((p.y as u16 as isize) << 16);
            let over = hit(packed) >= 0;
            SetCursor(LoadCursorW(
                null_mut(),
                if over { IDC_HAND } else { IDC_ARROW },
            ));
            return 1;
        }
        // Closing only closes the window; sounds keep playing from the tray.
        WM_DESTROY => {
            WINDOW = null_mut();
            DROP_WINDOW = null_mut(); // destroyed with its owner
            HOVER = -1;
            DRAGGING_SLIDER = false;
            if !PAPER_BITMAP.is_null() {
                DeleteObject(PAPER_BITMAP);
                PAPER_BITMAP = null_mut();
            }
        }
        _ => return DefWindowProcW(window, msg, wparam, lparam),
    }
    0
}

pub unsafe fn set_keyboard_pack(name: &str, path: Option<&std::path::Path>) {
    PACK_NAME = name.to_string();
    PACK_PATH = path
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !WINDOW.is_null() {
        InvalidateRect(WINDOW, null(), 0);
    }
}

pub unsafe fn set_mouse_pack(name: &str, path: Option<&std::path::Path>) {
    MOUSE_PACK_NAME = name.to_string();
    MOUSE_PACK_PATH = path
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !WINDOW.is_null() {
        InvalidateRect(WINDOW, null(), 0);
    }
}

/// Reflects the tray-owned state in the window.
pub unsafe fn sync(s: Settings) {
    MUTED_ON = s.muted;
    STARTUP_ON = s.startup;
    VOL = s.volume;
    MOUSE_VOL = s.mouse_volume;
    AUTO_UPDATE_ON = s.auto_update;
    LAST_CHECK = s.last_check;
    PITCH_ON = s.pitch;
    RELEASE_ON = s.release;
    HOTKEY_ON = s.hotkey;
    MUTED_APPS = s.muted_apps;
    APP_PACKS = s.app_packs;
    if !WINDOW.is_null() {
        InvalidateRect(WINDOW, null(), 0);
    }
}

/// The "Get more packs" hint while the list loads or a pack downloads;
/// empty restores the usual hint.
pub unsafe fn set_browse_status(text: &str) {
    BROWSE_STATUS = text.to_string();
    if !WINDOW.is_null() {
        InvalidateRect(WINDOW, null(), 0);
    }
}

/// The settings window, or null while it is closed.
pub unsafe fn window() -> HWND {
    WINDOW
}

pub unsafe fn set_update_checking() {
    UPDATE_STATE = UPD_CHECKING;
    if !WINDOW.is_null() {
        InvalidateRect(WINDOW, null(), 0);
    }
}

/// state: 2 current, 3 available, 4 failed.
pub unsafe fn set_update(state: u8, version: &str, url: &str, last_check: u64) {
    UPDATE_STATE = state;
    UPDATE_VERSION = version.to_string();
    UPDATE_URL = url.to_string();
    LAST_CHECK = last_check;
    if !WINDOW.is_null() {
        InvalidateRect(WINDOW, null(), 0);
    }
}

pub unsafe fn show(owner: HWND) {
    OWNER = owner;
    if !WINDOW.is_null() {
        ShowWindow(WINDOW, SW_RESTORE);
        SetForegroundWindow(WINDOW);
        return;
    }
    let screen = GetDC(null_mut());
    DPI = GetDeviceCaps(screen, LOGPIXELSY as _);
    ReleaseDC(null_mut(), screen);
    // Shrink on small screens, keeping the layout's proportions.
    let room_h = GetSystemMetrics(SM_CYSCREEN) - 100;
    let room_w = GetSystemMetrics(SM_CXSCREEN) - 100;
    DPI = DPI.min(room_h * 96 / H).min(room_w * 96 / W).max(48);
    PAGE_ACCENT = system_accent();

    let class = wide(CLASS);
    let instance = GetModuleHandleW(null());
    let mut wc: WNDCLASSW = std::mem::zeroed();
    wc.lpfnWndProc = Some(window_proc);
    wc.hInstance = instance;
    wc.lpszClassName = class.as_ptr();
    wc.hIcon = crate::win::app_icon();
    RegisterClassW(&wc); // fails harmlessly after the first time

    // A native frame: Windows draws the caption buttons (minimize/close),
    // handles dragging and corners, and the title bar follows the dark
    // caption color below. The client area stays exactly W×H.
    let (width, height) = (s(W), s(H));
    PAPER_BITMAP = make_paper(width, height);
    let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
    let mut outer = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    AdjustWindowRectEx(&mut outer, style, 0, 0);
    let (outer_w, outer_h) = (outer.right - outer.left, outer.bottom - outer.top);
    let x = (GetSystemMetrics(SM_CXSCREEN) - outer_w) / 2;
    let y = ((GetSystemMetrics(SM_CYSCREEN) - outer_h) / 2 - 20).max(0);
    WINDOW = CreateWindowExW(
        0,
        class.as_ptr(),
        wide("Clickity").as_ptr(),
        style,
        x,
        y,
        outer_w,
        outer_h,
        null_mut(),
        null_mut(),
        instance,
        null(),
    );
    if !WINDOW.is_null() {
        use windows_sys::Win32::Graphics::Dwm::*;
        let dark: i32 = 1;
        let caption: u32 = BACKGROUND;
        let title_text: u32 = TEXT;
        let _ = DwmSetWindowAttribute(
            WINDOW,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            &dark as *const i32 as *const c_void,
            size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            WINDOW,
            DWMWA_CAPTION_COLOR as u32,
            &caption as *const u32 as *const c_void,
            size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            WINDOW,
            DWMWA_TEXT_COLOR as u32,
            &title_text as *const u32 as *const c_void,
            size_of::<u32>() as u32,
        );
    }
    DragAcceptFiles(WINDOW, 1);
    SetTimer(WINDOW, STATS_TIMER, 1000, None);
    ShowWindow(WINDOW, SW_SHOW);
    SetForegroundWindow(WINDOW);
}

// ---------------------------------------------------------------------------
// The drop-down: a picker drawn like the rest of the window (tile, chip
// line and radius, Text face, hover fill, the nav's selection marker) that
// fades and slides in under the chip that opened it.

const DROP_CLASS: &str = "clickity-dropdown";
const DROP_W: i32 = 296;
const DROP_ROW: i32 = 34;
const DROP_PAD: i32 = 6;
const DROP_SEP: i32 = 9;
const DROP_MAX_H: i32 = 372;
const DROP_RADIUS: i32 = 14; // the chips' radius
const DROP_GAP: i32 = 6; // between the chip and the drop-down
const DROP_SLIDE: i32 = 8;
const DROP_FRAMES: i32 = 8; // 8 x 15 ms
const DROP_TIMER: usize = 1;
// Not in the WindowsAndMessaging bindings; as a pattern an undefined name
// would bind anything, so it is spelled out here.
const WM_MOUSELEAVE: u32 = 0x02A3;

/// One row of a drop-down.
#[derive(Clone)]
pub struct DropItem {
    label: String,
    detail: String,
    checked: bool,
    enabled: bool,
    separated: bool,
}

impl DropItem {
    pub fn new(label: impl Into<String>) -> Self {
        DropItem {
            label: label.into(),
            detail: String::new(),
            checked: false,
            enabled: true,
            separated: false,
        }
    }

    pub fn checked(mut self, on: bool) -> Self {
        self.checked = on;
        self
    }

    /// Quiet text at the right edge of the row.
    pub fn detail(mut self, text: impl Into<String>) -> Self {
        self.detail = text.into();
        self
    }

    pub fn disabled(mut self) -> Self {
        self.enabled = false;
        self
    }

    /// Draws a divider above this row.
    pub fn separated(mut self, on: bool) -> Self {
        self.separated = on;
        self
    }
}

static mut DROP_WINDOW: HWND = null_mut();
static mut DROP_ITEMS: Vec<DropItem> = Vec::new();
static mut DROP_PURPOSE: u32 = 0;
static mut DROP_MULTI: bool = false;
static mut DROP_HOVER: i32 = -1;
static mut DROP_SCROLL: i32 = 0;
static mut DROP_H: i32 = 0;
static mut DROP_FRAME: i32 = 0;
static mut DROP_X: i32 = 0; // final screen position, device pixels
static mut DROP_Y: i32 = 0;
static mut DROP_TRACKING: bool = false;
// The last drop-down to close, and when: a click on its own chip closes it
// rather than opening it again.
static mut DROP_CLOSED: (u32, u32) = (0, 0);

unsafe fn drop_items() -> &'static mut Vec<DropItem> {
    &mut *std::ptr::addr_of_mut!(DROP_ITEMS)
}

/// Each row's top and bottom in content units, and the content height.
unsafe fn drop_layout() -> (Vec<(i32, i32)>, i32) {
    let mut y = DROP_PAD;
    let mut rows = Vec::new();
    for item in drop_items().iter() {
        if item.separated {
            y += DROP_SEP;
        }
        rows.push((y, y + DROP_ROW));
        y += DROP_ROW;
    }
    (rows, y + DROP_PAD)
}

/// Opens a drop-down under the chip of the row labelled `anchor`. Choices
/// come back to the owner as WM_DROP_PICK (wparam: item, lparam:
/// `purpose`); hovering an item sends WM_DROP_HOVER. A `multi` drop-down is
/// a checklist: picking toggles the item and keeps it open.
pub unsafe fn open_dropdown(purpose: u32, anchor: &str, mut items: Vec<DropItem>, multi: bool) {
    if WINDOW.is_null() {
        return;
    }
    let (closed_purpose, closed_at) = *std::ptr::addr_of!(DROP_CLOSED);
    if closed_purpose == purpose
        && windows_sys::Win32::System::SystemInformation::GetTickCount().wrapping_sub(closed_at)
            < 250
    {
        return;
    }
    close_dropdown();
    if items.is_empty() {
        items.push(DropItem::new("Nothing to show yet").disabled());
    }
    *drop_items() = items;
    DROP_PURPOSE = purpose;
    DROP_MULTI = multi;
    DROP_HOVER = -1;
    DROP_SCROLL = 0;
    DROP_FRAME = 0;
    DROP_TRACKING = false;
    let (_, content) = drop_layout();
    DROP_H = content.min(DROP_MAX_H);

    // Under the anchor's chip, right edges aligned; above it if the screen
    // runs out.
    let (mut top, mut chip_top) = (HEADER, HEADER);
    for row in placed() {
        if row.label == anchor {
            let mid = (row.top + row.bottom) / 2;
            chip_top = mid - 14;
            top = mid + 14 + DROP_GAP;
        }
    }
    let mut origin = POINT {
        x: s(RIGHT - DROP_W),
        y: s(top),
    };
    ClientToScreen(WINDOW, &mut origin);
    if origin.y + s(DROP_H) > GetSystemMetrics(SM_CYSCREEN) - s(8) {
        let mut above = POINT {
            x: 0,
            y: s(chip_top - DROP_GAP - DROP_H),
        };
        ClientToScreen(WINDOW, &mut above);
        origin.y = above.y.max(0);
    }
    DROP_X = origin.x;
    DROP_Y = origin.y;

    let class = wide(DROP_CLASS);
    let instance = GetModuleHandleW(null());
    let mut wc: WNDCLASSW = std::mem::zeroed();
    wc.style = CS_DROPSHADOW;
    wc.lpfnWndProc = Some(drop_proc);
    wc.hInstance = instance;
    wc.lpszClassName = class.as_ptr();
    wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
    RegisterClassW(&wc); // fails harmlessly after the first time
    let (w, h) = (s(DROP_W), s(DROP_H));
    DROP_WINDOW = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOOLWINDOW,
        class.as_ptr(),
        class.as_ptr(),
        WS_POPUP,
        DROP_X,
        DROP_Y - s(DROP_SLIDE),
        w,
        h,
        WINDOW,
        null_mut(),
        instance,
        null(),
    );
    if DROP_WINDOW.is_null() {
        return;
    }
    let r = s(DROP_RADIUS);
    SetWindowRgn(DROP_WINDOW, CreateRoundRectRgn(0, 0, w + 1, h + 1, r, r), 1);
    SetLayeredWindowAttributes(DROP_WINDOW, 0, 0, LWA_ALPHA);
    ShowWindow(DROP_WINDOW, SW_SHOW);
    SetForegroundWindow(DROP_WINDOW);
    SetTimer(DROP_WINDOW, DROP_TIMER, 15, None);
}

pub unsafe fn close_dropdown() {
    if !DROP_WINDOW.is_null() {
        DestroyWindow(DROP_WINDOW);
    }
}

/// The item under a client y (device pixels), if any.
unsafe fn drop_item_at(y: i32) -> i32 {
    let (rows, _) = drop_layout();
    let unit_y = y * 96 / DPI + DROP_SCROLL;
    rows.iter()
        .position(|&(top, bottom)| unit_y >= top && unit_y < bottom)
        .map_or(-1, |i| i as i32)
}

unsafe fn drop_set_hover(index: i32) {
    if index == DROP_HOVER {
        return;
    }
    DROP_HOVER = index;
    InvalidateRect(DROP_WINDOW, null(), 0);
    if index >= 0 && drop_items()[index as usize].enabled {
        PostMessageW(OWNER, WM_DROP_HOVER, index as WPARAM, DROP_PURPOSE as LPARAM);
    }
}

/// Keeps a row in view after keyboard moves.
unsafe fn drop_reveal(index: i32) {
    let (rows, content) = drop_layout();
    let Some(&(top, bottom)) = rows.get(index as usize) else {
        return;
    };
    let view = DROP_H - 2 * DROP_PAD;
    if top - DROP_PAD < DROP_SCROLL {
        DROP_SCROLL = top - DROP_PAD;
    } else if bottom + DROP_PAD > DROP_SCROLL + view + 2 * DROP_PAD {
        DROP_SCROLL = bottom + DROP_PAD - DROP_H;
    }
    DROP_SCROLL = DROP_SCROLL.clamp(0, (content - DROP_H).max(0));
}

unsafe fn drop_pick(index: i32) {
    let items = drop_items();
    let Some(item) = items.get_mut(index.max(0) as usize) else {
        return;
    };
    if index < 0 || !item.enabled {
        return;
    }
    PostMessageW(OWNER, WM_DROP_PICK, index as WPARAM, DROP_PURPOSE as LPARAM);
    if DROP_MULTI {
        item.checked = !item.checked;
        InvalidateRect(DROP_WINDOW, null(), 0);
    } else {
        close_dropdown();
    }
}

/// The next enabled row from `from` in direction `step`, wrapping.
unsafe fn drop_step(from: i32, step: i32) -> i32 {
    let items = drop_items();
    let n = items.len() as i32;
    let mut i = from;
    for _ in 0..n {
        i = if i < 0 && step < 0 {
            n - 1
        } else {
            (i + step).rem_euclid(n)
        };
        if items[i as usize].enabled {
            return i;
        }
    }
    from
}

unsafe fn drop_paint(window: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let target = BeginPaint(window, &mut ps);
    let mut all: RECT = std::mem::zeroed();
    GetClientRect(window, &mut all);
    let dc = CreateCompatibleDC(target);
    let canvas = CreateCompatibleBitmap(target, all.right, all.bottom);
    let old_canvas = SelectObject(dc, canvas);
    SetBkMode(dc, TRANSPARENT as _);

    let background = CreateSolidBrush(TILE);
    FillRect(dc, &all, background);
    DeleteObject(background);
    panel(dc, [0, 0, DROP_W, DROP_H], TILE, CHIP_LINE, DROP_RADIUS);

    let (rows, _) = drop_layout();
    IntersectClipRect(dc, 0, s(DROP_PAD - 2), all.right, s(DROP_H - DROP_PAD + 2));
    let scroll = *std::ptr::addr_of!(DROP_SCROLL);
    let hover = *std::ptr::addr_of!(DROP_HOVER);
    for (i, (item, &(top, bottom))) in drop_items().iter().zip(rows.iter()).enumerate() {
        let (top, bottom) = (top - scroll, bottom - scroll);
        if bottom < 0 || top > DROP_H {
            continue;
        }
        if item.separated {
            let y = top - DROP_SEP / 2 - 1;
            line(dc, DIVIDER, 1, (DROP_PAD + 10, y), (DROP_W - DROP_PAD - 10, y));
        }
        if i as i32 == hover && item.enabled {
            panel(
                dc,
                [DROP_PAD, top, DROP_W - DROP_PAD, bottom],
                HOVER_FILL,
                HOVER_FILL,
                10,
            );
        }
        // The nav's marker: a longer accent line when chosen, a short quiet
        // one otherwise.
        let mid = (top + bottom) / 2;
        if item.checked {
            line(dc, PAGE_ACCENT, 2, (DROP_PAD + 10, mid), (DROP_PAD + 24, mid));
        } else {
            line(dc, PLACEHOLDER, 1, (DROP_PAD + 10, mid), (DROP_PAD + 18, mid));
        }
        let color = if !item.enabled {
            PLACEHOLDER
        } else if item.checked || i as i32 == hover {
            TEXT
        } else {
            SUBTEXT
        };
        let detail_w = if item.detail.is_empty() { 0 } else { 96 };
        text(
            dc,
            &item.label,
            [DROP_PAD + 34, top, DROP_W - DROP_PAD - 12 - detail_w, bottom],
            TEXT_FACE,
            14,
            if item.checked { 600 } else { 400 },
            0,
            color,
            DT_LEFT,
        );
        if detail_w > 0 {
            small(
                dc,
                &item.detail,
                [DROP_W - DROP_PAD - 12 - detail_w, top, DROP_W - DROP_PAD - 12, bottom],
                if item.enabled { SUBTEXT } else { PLACEHOLDER },
                DT_RIGHT,
            );
        }
    }

    BitBlt(target, 0, 0, all.right, all.bottom, dc, 0, 0, SRCCOPY);
    SelectObject(dc, old_canvas);
    DeleteObject(canvas);
    DeleteDC(dc);
    EndPaint(window, &ps);
}

unsafe extern "system" fn drop_proc(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => drop_paint(window),
        WM_ERASEBKGND => return 1,
        // Opening: fade in while sliding down into place (ease-out).
        WM_TIMER if wparam == DROP_TIMER => {
            DROP_FRAME += 1;
            let t = (DROP_FRAME as f32 / DROP_FRAMES as f32).min(1.0);
            let eased = 1.0 - (1.0 - t) * (1.0 - t);
            SetLayeredWindowAttributes(window, 0, (eased * 255.0) as u8, LWA_ALPHA);
            let offset = ((1.0 - eased) * s(DROP_SLIDE) as f32) as i32;
            SetWindowPos(
                window,
                null_mut(),
                DROP_X,
                DROP_Y - offset,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if t >= 1.0 {
                KillTimer(window, DROP_TIMER);
            }
        }
        WM_MOUSEMOVE => {
            if !DROP_TRACKING {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: window,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut track);
                DROP_TRACKING = true;
            }
            drop_set_hover(drop_item_at(point(lparam).1));
        }
        WM_MOUSELEAVE => {
            DROP_TRACKING = false;
            drop_set_hover(-1);
        }
        WM_LBUTTONUP => drop_pick(drop_item_at(point(lparam).1)),
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) & 0xffff) as u16 as i16 as i32;
            let (_, content) = drop_layout();
            DROP_SCROLL =
                (DROP_SCROLL - delta * DROP_ROW / 120).clamp(0, (content - DROP_H).max(0));
            InvalidateRect(window, null(), 0);
        }
        WM_KEYDOWN => match wparam as u16 {
            VK_ESCAPE => close_dropdown(),
            VK_DOWN | VK_UP => {
                let step = if wparam as u16 == VK_DOWN { 1 } else { -1 };
                let next = drop_step(DROP_HOVER, step);
                drop_reveal(next);
                drop_set_hover(next);
                InvalidateRect(window, null(), 0);
            }
            VK_RETURN | VK_SPACE => drop_pick(DROP_HOVER),
            _ => {}
        },
        // Clicking anywhere else closes it, like a menu.
        WM_ACTIVATE if (wparam & 0xffff) as u32 == WA_INACTIVE => {
            PostMessageW(window, WM_CLOSE, 0, 0);
        }
        WM_DESTROY => {
            if DROP_WINDOW == window {
                DROP_WINDOW = null_mut();
                DROP_CLOSED = (
                    DROP_PURPOSE,
                    windows_sys::Win32::System::SystemInformation::GetTickCount(),
                );
            }
        }
        _ => return DefWindowProcW(window, msg, wparam, lparam),
    }
    0
}
