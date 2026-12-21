//! The Clickity window, in the style of Wisp's Settings: a dark paper
//! gradient, a sidebar, huge lowercase Display headings and quiet rows.
//! Typography follows Wisp exactly: Segoe UI Variable Display (Black) for
//! headings and the wordmark, Segoe UI Variable Text (Medium/Regular) for
//! rows. Drawn with plain GDI. It only exists while open, and repaints
//! only when Windows asks.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::win::{
    wide, WM_CHECK_UPDATE, WM_CHOOSE, WM_CHOOSE_MOUSE, WM_DOWNLOAD_UPDATE, WM_TOGGLE_AUTO_UPDATE,
    WM_TOGGLE_MUTE, WM_TOGGLE_STARTUP, WM_VOLUME,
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

const STIKI: &str = "https://stiki.dakshsharma.tech";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const PAGES: [&str; 2] = ["general", "about"];

// Hit codes. (Minimize/close are the native caption buttons now.)
const HIT_NAV: i32 = 10; // + page index
const HIT_CHOOSE: i32 = 20;
const HIT_MUTE: i32 = 22;
const HIT_STARTUP: i32 = 23;
const HIT_STIKI: i32 = 24;
const HIT_SLIDER: i32 = 25;
const HIT_AUTOUPDATE: i32 = 26;
const HIT_UPDATE_STATUS: i32 = 27;
const HIT_CHOOSE_MOUSE: i32 = 28;

// Update-check states shown on the general page.
const UPD_IDLE: u8 = 0;
const UPD_CHECKING: u8 = 1;
const UPD_AVAILABLE: u8 = 3;
const UPD_FAILED: u8 = 4;

#[derive(Clone, PartialEq)]
enum Control {
    Toggle(bool),
    Chip(String),
    Slider,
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
static mut HOVER: i32 = -1;
static mut DRAGGING_SLIDER: bool = false;
static mut DPI: i32 = 96;
static mut PAPER_BITMAP: HBITMAP = null_mut();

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

fn open_link(url: &'static str) {
    std::thread::spawn(move || unsafe {
        ShellExecuteW(
            null_mut(),
            wide("open").as_ptr(),
            wide(url).as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    });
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
    fn new(section: Option<&'static str>, label: &str, hint: &str, control: Control) -> Self {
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
    let pack_path = &*std::ptr::addr_of!(PACK_PATH);
    let pack_name = &*std::ptr::addr_of!(PACK_NAME);
    if *std::ptr::addr_of!(PAGE) == 1 {
        return vec![
            Spec::new(
                Some("app"),
                "Clickity",
                "Mechanical Keyboard sounds from any sound packs.",
                Control::Value(VERSION.into()),
            ),
            Spec::new(
                Some("maker"),
                "STIKI",
                "Sticky notes that stay at the edge of your screen.",
                Control::Chip("Open".into()),
            ),
        ];
    }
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
            "Volume",
            "How loud key presses play.",
            Control::Slider,
        ),
        Spec::new(
            Some("playback"),
            "Mute",
            "Silence key sounds without unloading the pack.",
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
        Spec {
            section: None,
            label: "Update status".into(),
            hint: update_hint(),
            subhint: String::new(),
            control: Control::Chip(update_button.into()),
        },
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
            _ => HIT_STARTUP,
        },
        Control::Chip(_) => match row.label.as_str() {
            "Keyboard pack" => HIT_CHOOSE,
            "Mouse pack" => HIT_CHOOSE_MOUSE,
            "Update status" => HIT_UPDATE_STATUS,
            _ => HIT_STIKI,
        },
        Control::Slider => HIT_SLIDER,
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
            Control::Slider => {
                let (left, right) = slider_track(&row);
                let vol = (*std::ptr::addr_of!(VOL)).min(200) as i32;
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

unsafe fn slider_value_at(x: i32) -> u32 {
    // Find the slider row (general page) and map the device x onto 0..=200.
    for row in placed() {
        if row.control == Control::Slider {
            let (left, right) = slider_track(&row);
            let lx = s(left);
            let rx = s(right);
            if rx <= lx {
                return VOL;
            }
            let v = (x - lx) * 200 / (rx - lx);
            return v.clamp(0, 200) as u32;
        }
    }
    VOL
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
                VOL = slider_value_at(point(lparam).0);
                InvalidateRect(window, null(), 0);
            } else {
                set_hover(hit(lparam), window);
            }
        }
        WM_LBUTTONDOWN => {
            let (x, y) = point(lparam);
            // Slider rows start a drag.
            let mut on_slider = false;
            for row in placed() {
                if row.control == Control::Slider
                    && inside([CONTENT, row.top, RIGHT, row.bottom], x, y)
                {
                    on_slider = true;
                }
            }
            if on_slider {
                DRAGGING_SLIDER = true;
                VOL = slider_value_at(x);
                SetCapture(window);
                InvalidateRect(window, null(), 0);
            }
        }
        WM_LBUTTONUP => {
            if DRAGGING_SLIDER {
                DRAGGING_SLIDER = false;
                ReleaseCapture();
                PostMessageW(OWNER, WM_VOLUME, VOL as WPARAM, 0);
                return 0;
            }
            match hit(lparam) {
                code if code >= HIT_NAV && code < HIT_NAV + PAGES.len() as i32 => {
                    PAGE = (code - HIT_NAV) as usize;
                    InvalidateRect(window, null(), 0);
                }
                HIT_CHOOSE => {
                    PostMessageW(OWNER, WM_CHOOSE, window as WPARAM, 0);
                }
                HIT_CHOOSE_MOUSE => {
                    PostMessageW(OWNER, WM_CHOOSE_MOUSE, window as WPARAM, 0);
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
                HIT_STIKI => {
                    open_link(STIKI);
                }
                _ => {}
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

/// Reflects the tray-owned state (mute, startup, volume, updates) in the window.
pub unsafe fn sync(muted: bool, startup: bool, volume: u32, auto_update: bool, last_check: u64) {
    MUTED_ON = muted;
    STARTUP_ON = startup;
    VOL = volume;
    AUTO_UPDATE_ON = auto_update;
    LAST_CHECK = last_check;
    if !WINDOW.is_null() {
        InvalidateRect(WINDOW, null(), 0);
    }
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
    ShowWindow(WINDOW, SW_SHOW);
    SetForegroundWindow(WINDOW);
}
