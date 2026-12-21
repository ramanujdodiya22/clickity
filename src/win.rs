//! Windows front end: a tray icon, the window, and a low-level keyboard hook.
//! The hook also sees keys Windows keeps for itself, such as Tab in Alt+Tab.

use crate::audio::{self, Msg, MOUSE_VOLUME, PITCH_VARIATION, SYNTH_RELEASE, VOLUME};
use crate::{keys, pack, ui};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc::Sender, Arc, OnceLock};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::System::Threading::{
    CreateMutexW, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows_sys::Win32::UI::Controls::Dialogs::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CLASS: &str = "keythock-window";
const WM_TRAY: u32 = WM_APP + 1;
pub const WM_CHOOSE: u32 = WM_APP + 3;
const WM_SHOW: u32 = WM_APP + 4;
pub const WM_TOGGLE_MUTE: u32 = WM_APP + 5;
pub const WM_TOGGLE_STARTUP: u32 = WM_APP + 6;
pub const WM_VOLUME: u32 = WM_APP + 7; // wparam carries the percent
pub const WM_TOGGLE_AUTO_UPDATE: u32 = WM_APP + 8;
pub const WM_CHECK_UPDATE: u32 = WM_APP + 9;
pub const WM_CHOOSE_MOUSE: u32 = WM_APP + 11;
pub const WM_DOWNLOAD_UPDATE: u32 = WM_APP + 12;
const WM_UPDATE_DONE: u32 = WM_APP + 13; // wparam: 1 downloaded, 0 failed
const WM_UPDATE_RESULT: u32 = WM_APP + 10; // wparam: 0 failed, 1 current, 2 available; lparam: Box<String> "version\nurl"
const ID_WINDOW: usize = 5;
const DAY_SECS: u64 = 86_400;
// Updates and the pack collection come from this GitHub repository.
const RELEASES_API: &str = "/repos/ramanujdodiya22/clickity/releases/latest";

static KEYS: OnceLock<Sender<Msg>> = OnceLock::new();
static MUTED: AtomicBool = AtomicBool::new(false);
static CHECKING: AtomicBool = AtomicBool::new(false);
static DOWNLOADING: AtomicBool = AtomicBool::new(false);
static AUTO_UPDATE: AtomicBool = AtomicBool::new(true);
const ID_OPEN: usize = 1;
const ID_OPEN_MOUSE: usize = 6;
const ID_KB_OFF: usize = 7;
const ID_MOUSE_OFF: usize = 8;
const ID_MUTE: usize = 2;
const ID_STARTUP: usize = 3;
const ID_QUIT: usize = 4;
const ID_VOLUME: usize = 1000; // + percent
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
/// Passed by the Run entry so a sign-in start stays in the tray.
const BACKGROUND_ARG: &str = "--background";
pub const WM_MOUSE_VOLUME: u32 = WM_APP + 14; // wparam carries the percent
pub const WM_TOGGLE_PITCH: u32 = WM_APP + 15;
pub const WM_TOGGLE_RELEASE: u32 = WM_APP + 16;
pub const WM_BROWSE_PACKS: u32 = WM_APP + 17;
const WM_CATALOG: u32 = WM_APP + 18; // wparam: 1 fetched; lparam: Box<Vec<(name, url)>>
const WM_PACK_DOWNLOADED: u32 = WM_APP + 19; // wparam: 1 ok; lparam: Box<PathBuf>
pub const WM_CHOOSE_MUTED_APPS: u32 = WM_APP + 20;
pub const WM_CHOOSE_APP_PACKS: u32 = WM_APP + 21;
pub const WM_IMPORT: u32 = WM_APP + 22; // lparam: Box<Vec<PathBuf>>
pub const WM_DROP_PICK: u32 = WM_APP + 23; // wparam: item; lparam: purpose
pub const WM_DROP_HOVER: u32 = WM_APP + 24; // wparam: item; lparam: purpose
/// The packs in the repository's assets folder, as GitHub lists them.
const CATALOG_API: &str = "/repos/ramanujdodiya22/clickity/contents/assets";
const HOTKEY_MUTE: i32 = 1;
const TIMER_STATS: usize = 1;
const STATS_EVERY_MS: u32 = 60_000;
const ID_KB_PACK: usize = 2000; // + index in the tray's keyboard pack list
const ID_MOUSE_PACK: usize = 3000;
const PACK_IDS: usize = 1000; // room for each tray pack list
const MAX_APPS: usize = 40;

static MAIN_WINDOW: AtomicUsize = AtomicUsize::new(0);
/// Set while an app on the muted list is in front.
static APP_MUTED: AtomicBool = AtomicBool::new(false);
static BROWSING: AtomicBool = AtomicBool::new(false);
/// Key presses not yet added to the saved daily counts.
static TODAY_KEYS: AtomicU32 = AtomicU32::new(0);
/// Presses per second over the last minute, for the typing speed.
static MINUTE_KEYS: [AtomicU32; 60] = [const { AtomicU32::new(0) }; 60];
static MINUTE_SECS: [AtomicU64; 60] = [const { AtomicU64::new(0) }; 60];

struct App {
    tx: Sender<Msg>,
    pack_path: Option<PathBuf>,
    pack_name: String,
    mouse_pack_path: Option<PathBuf>,
    mouse_pack_name: String,
    taskbar_created: u32,
    last_check: u64, // unix seconds; 0 = never checked
    auto_update: bool,
    update_version: String, // empty unless a newer release is known
    update_url: String,
    kb_pack: Option<Arc<pack::Pack>>, // the chosen keyboard pack, loaded
    active_kb: Option<PathBuf>,       // the keyboard pack playing now
    app_pack_cache: HashMap<PathBuf, Arc<pack::Pack>>,
    kinds: HashMap<PathBuf, (bool, bool)>, // (keyboard, mouse) per pack
    preview: Option<(PathBuf, Arc<pack::Pack>)>,
    menu_items: Vec<(usize, PathBuf)>, // packs in the open menu, for previews
    previewed: usize,
    muted_apps: Vec<String>,           // lower-case exe names
    app_packs: Vec<(String, PathBuf)>, // exe name, its keyboard pack
    foreground: String,
    hotkey_ok: bool,
    stats_day: String,        // YYYY-MM-DD, local
    stats: Vec<(String, u32)>, // saved keys per day
    // What the open settings drop-down lists, by item index.
    drop_paths: Vec<Option<PathBuf>>, // packs; None is "Browse" or "Same as"
    drop_apps: Vec<String>,
    drop_catalog: Vec<(String, String)>, // file name, download URL
    pending_app: String,                 // the app whose pack is being chosen
}

pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn check_is_due(last_check: u64) -> bool {
    last_check == 0 || now_unix().saturating_sub(last_check) >= DAY_SECS
}

/// Pushes the tray-owned state into the settings window.
unsafe fn sync_ui(app: *const App) {
    let app_packs: Vec<String> = (*app)
        .app_packs
        .iter()
        .map(|(exe, path)| format!("{exe}: {}", pack_label(path)))
        .collect();
    ui::sync(ui::Settings {
        muted: MUTED.load(Ordering::Relaxed),
        startup: starts_with_windows(),
        volume: VOLUME.load(Ordering::Relaxed),
        mouse_volume: MOUSE_VOLUME.load(Ordering::Relaxed).min(200),
        auto_update: (*app).auto_update,
        last_check: (*app).last_check,
        pitch: PITCH_VARIATION.load(Ordering::Relaxed),
        release: SYNTH_RELEASE.load(Ordering::Relaxed),
        hotkey: (*app).hotkey_ok,
        muted_apps: (*app).muted_apps.join(", "),
        app_packs: app_packs.join(", "),
    });
}

/// Parses the GitHub latest-release JSON into (version without the leading
/// "v", download URL): the Windows installer asset when the release has
/// one, so "Download" in the window installs in place instead of sending
/// the user to the release page to reinstall by hand.
pub(crate) fn parse_release_json(body: &str) -> Option<(String, String)> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let tag = value.get("tag_name")?.as_str()?;
    let asset = value
        .get("assets")
        .and_then(|a| a.as_array())
        .and_then(|assets| {
            assets.iter().find(|a| {
                a.get("name").and_then(|n| n.as_str()) == Some("Clickity-windows-x64.exe")
            })
        });
    let url = asset
        .and_then(|a| a.get("browser_download_url"))
        .and_then(|u| u.as_str())
        .or_else(|| value.get("html_url")?.as_str())?;
    Some((
        tag.strip_prefix('v').unwrap_or(tag).to_string(),
        url.to_string(),
    ))
}

/// True when `remote` is a strictly newer dotted version than `local`.
pub(crate) fn is_newer(remote: &str, local: &str) -> bool {
    let num = |s: &str| {
        s.chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse::<u64>()
            .unwrap_or(0)
    };
    let mut remote = remote.split('.').map(num);
    let mut local = local.split('.').map(num);
    loop {
        match (remote.next(), local.next()) {
            (Some(r), Some(l)) if r != l => return r > l,
            (Some(_), Some(_)) => {}
            (Some(r), None) => return r > 0,
            _ => return false,
        }
    }
}

/// One WinHTTP GET of the latest-release JSON. No new dependency, and it
/// runs on its own thread so typing never waits on the network.
unsafe fn fetch_latest_release() -> Option<(String, String)> {
    parse_release_json(&github_api(RELEASES_API)?)
}

/// One WinHTTP GET to api.github.com: the response body, None on failure.
unsafe fn github_api(api_path: &str) -> Option<String> {
    use windows_sys::Win32::Networking::WinHttp::*;
    let agent = wide(format!("Clickity/{}", env!("CARGO_PKG_VERSION")));
    let session = WinHttpOpen(
        agent.as_ptr(),
        WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
        null(),
        null(),
        0,
    );
    if session.is_null() {
        return None;
    }
    WinHttpSetTimeouts(session, 5_000, 5_000, 5_000, 10_000);
    let server = wide("api.github.com");
    let connect = WinHttpConnect(session, server.as_ptr(), 443, 0);
    if connect.is_null() {
        WinHttpCloseHandle(session);
        return None;
    }
    let verb = wide("GET");
    let path = wide(api_path);
    let request = WinHttpOpenRequest(
        connect,
        verb.as_ptr(),
        path.as_ptr(),
        null(),
        null(),
        null(),
        WINHTTP_FLAG_SECURE,
    );
    if request.is_null() {
        WinHttpCloseHandle(connect);
        WinHttpCloseHandle(session);
        return None;
    }
    let headers = wide("Accept: application/vnd.github+json\r\n");
    let sent = WinHttpSendRequest(request, headers.as_ptr(), u32::MAX, null(), 0, 0, 0);
    let received = sent != 0 && WinHttpReceiveResponse(request, null_mut()) != 0;
    let mut body: Vec<u8> = Vec::new();
    if received {
        let mut buffer = [0u8; 4096];
        loop {
            let mut read: u32 = 0;
            if WinHttpReadData(
                request,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut read,
            ) == 0
                || read == 0
            {
                break;
            }
            body.extend_from_slice(&buffer[..read as usize]);
        }
    }
    WinHttpCloseHandle(request);
    WinHttpCloseHandle(connect);
    WinHttpCloseHandle(session);
    if !received {
        return None;
    }
    Some(String::from_utf8_lossy(&body).into_owned())
}

/// Runs one check on a thread and posts WM_UPDATE_RESULT back to the
/// hidden owner window, which owns all state and persistence.
fn spawn_update_check(window: HWND) {
    if CHECKING.swap(true, Ordering::Relaxed) {
        return;
    }
    let window = window as usize; // HWND is not Send; it is only posted to
    std::thread::spawn(move || {
        let window = window as HWND;
        let (code, payload) = match unsafe { fetch_latest_release() } {
            Some((version, url)) if is_newer(&version, env!("CARGO_PKG_VERSION")) => {
                (2usize, format!("{version}\n{url}"))
            }
            Some(_) => (1usize, String::new()),
            None => (0usize, String::new()),
        };
        let boxed = Box::new(payload);
        let lparam = Box::into_raw(boxed) as LPARAM;
        unsafe {
            PostMessageW(window, WM_UPDATE_RESULT, code as WPARAM, lparam);
        }
        CHECKING.store(false, Ordering::Relaxed);
    });
}

/// Nothing persists between runs, so the daily cadence is kept by this
/// thread: it wakes once a day and asks for a check while auto-update
/// is on. The startup check covers the first day of each run.
fn spawn_daily_poller(window: HWND) {
    let window = window as usize;
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(DAY_SECS));
        if AUTO_UPDATE.load(Ordering::Relaxed) {
            unsafe {
                PostMessageW(window as HWND, WM_CHECK_UPDATE, 0, 0);
            }
        }
    });
}

fn update_installer_path(version: &str) -> PathBuf {
    std::env::temp_dir().join(format!("Clickity-{version}-setup.exe"))
}

unsafe fn query_header(request: *mut std::ffi::c_void, level: u32) -> Option<String> {
    use windows_sys::Win32::Networking::WinHttp::*;
    let mut size: u32 = 0;
    WinHttpQueryHeaders(request, level, null(), null_mut(), &mut size, null_mut());
    if size == 0 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize) / 2];
    if WinHttpQueryHeaders(
        request,
        level,
        null(),
        buf.as_mut_ptr().cast(),
        &mut size,
        null_mut(),
    ) == 0
    {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(
        OsString::from_wide(&buf[..end])
            .to_string_lossy()
            .into_owned(),
    )
}

/// Downloads `url` to `dest`, following the redirects GitHub asset URLs
/// answer with. Runs on its own thread; typing never waits on it.
unsafe fn download_asset(url: &str, dest: &std::path::Path) -> bool {
    use std::io::Write;
    use windows_sys::Win32::Networking::WinHttp::*;
    let mut current = url.to_string();
    for _ in 0..6 {
        let Some(rest) = current.strip_prefix("https://") else {
            return false;
        };
        let Some((host, path)) = rest.split_once('/') else {
            return false;
        };
        let path = format!("/{path}");
        let agent = wide(format!("Clickity/{}", env!("CARGO_PKG_VERSION")));
        let session = WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            null(),
            null(),
            0,
        );
        if session.is_null() {
            return false;
        }
        WinHttpSetTimeouts(session, 10_000, 10_000, 30_000, 30_000);
        let server = wide(host);
        let connect = WinHttpConnect(session, server.as_ptr(), 443, 0);
        if connect.is_null() {
            WinHttpCloseHandle(session);
            return false;
        }
        let verb = wide("GET");
        let object = wide(&path);
        let request = WinHttpOpenRequest(
            connect,
            verb.as_ptr(),
            object.as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        );
        if request.is_null() {
            WinHttpCloseHandle(connect);
            WinHttpCloseHandle(session);
            return false;
        }
        let sent = WinHttpSendRequest(request, null(), u32::MAX, null_mut(), 0, 0, 0);
        let received = sent != 0 && WinHttpReceiveResponse(request, null_mut()) != 0;
        if !received {
            WinHttpCloseHandle(request);
            WinHttpCloseHandle(connect);
            WinHttpCloseHandle(session);
            return false;
        }
        let mut code: u32 = 0;
        let mut size: u32 = std::mem::size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            &mut code as *mut u32 as *mut std::ffi::c_void,
            &mut size,
            null_mut(),
        );
        match code {
            200 => {
                let ok = std::fs::File::create(dest).is_ok_and(|mut file| {
                    let mut buffer = [0u8; 8192];
                    loop {
                        let mut read: u32 = 0;
                        if WinHttpReadData(
                            request,
                            buffer.as_mut_ptr().cast(),
                            buffer.len() as u32,
                            &mut read,
                        ) == 0
                        {
                            return false;
                        }
                        if read == 0 {
                            return file.flush().is_ok();
                        }
                        if file.write_all(&buffer[..read as usize]).is_err() {
                            return false;
                        }
                    }
                });
                WinHttpCloseHandle(request);
                WinHttpCloseHandle(connect);
                WinHttpCloseHandle(session);
                if !ok {
                    let _ = std::fs::remove_file(dest);
                }
                return ok;
            }
            301 | 302 | 303 | 307 | 308 => {
                let next = query_header(request, WINHTTP_QUERY_LOCATION);
                WinHttpCloseHandle(request);
                WinHttpCloseHandle(connect);
                WinHttpCloseHandle(session);
                let Some(next) = next else { return false };
                current = next;
            }
            _ => {
                WinHttpCloseHandle(request);
                WinHttpCloseHandle(connect);
                WinHttpCloseHandle(session);
                return false;
            }
        }
    }
    false
}

/// Downloads the installer in the background and posts WM_UPDATE_DONE.
fn spawn_update_download(window: HWND, url: String, version: String) {
    if DOWNLOADING.swap(true, Ordering::Relaxed) {
        return;
    }
    let window = window as usize;
    std::thread::spawn(move || {
        let ok = unsafe { download_asset(&url, &update_installer_path(&version)) };
        DOWNLOADING.store(false, Ordering::Relaxed);
        unsafe {
            PostMessageW(window as HWND, WM_UPDATE_DONE, ok as WPARAM, 0);
        }
    });
}

unsafe fn balloon(window: HWND, text: &str) {
    let mut data: NOTIFYICONDATAW = std::mem::zeroed();
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = window;
    data.uID = 1;
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_INFO;
    data.uCallbackMessage = WM_TRAY;
    data.hIcon = app_icon();
    let title: Vec<u16> = "Clickity update available"
        .encode_utf16()
        .chain([0])
        .collect();
    for (d, s) in data.szInfoTitle.iter_mut().zip(title.iter().take(63)) {
        *d = *s;
    }
    for (d, s) in data.szInfo.iter_mut().zip(text.encode_utf16().take(255)) {
        *d = s;
    }
    Shell_NotifyIconW(NIM_MODIFY, &data);
}

unsafe fn message(text: &str) {
    MessageBoxW(
        null_mut(),
        wide(text).as_ptr(),
        wide("Clickity").as_ptr(),
        MB_OK | MB_ICONWARNING,
    );
}

// Dialogs run a nested message loop that re-enters window_proc, so these take a
// raw pointer and never hold a reference to App across a dialog.
unsafe fn install(app: *mut App, p: pack::Pack, path: PathBuf, mouse: bool) -> bool {
    // A pack that loaded is remembered, so quitting and relaunching Clickity
    // brings the same sounds back instead of starting silent.
    if mouse {
        (*app).mouse_pack_name = p.name.clone();
        let _ = (*app).tx.send(Msg::LoadMouse(Arc::new(p)));
        (*app).mouse_pack_path = Some(path.clone());
        crate::persist::remember_mouse(&path);
        ui::set_mouse_pack(&(*app).mouse_pack_name, Some(&path));
    } else {
        (*app).pack_name = p.name.clone();
        (*app).kb_pack = Some(Arc::new(p));
        (*app).pack_path = Some(path.clone());
        (*app).active_kb = None;
        crate::persist::remember_keyboard(&path);
        ui::set_keyboard_pack(&(*app).pack_name, Some(&path));
        // Plays it now, unless the app in front has a pack of its own.
        apply_app_rules(app);
    }
    true
}

/// Loads a pack into the slot the user chose it for.
unsafe fn load_as(app: *mut App, path: PathBuf, mouse: bool) -> bool {
    match pack::load(&path) {
        Ok(p) => install(app, p, path, mouse),
        Err(e) => {
            message(&format!("Could not load {}\n\n{e}", path.display()));
            false
        }
    }
}

/// Loads a pack into whichever slot its definitions belong to.
unsafe fn load_auto(app: *mut App, path: PathBuf) -> bool {
    match pack::load(&path) {
        Ok(p) => {
            let mouse = p.defines_mouse() && !p.defines_keyboard();
            install(app, p, path, mouse)
        }
        Err(e) => {
            message(&format!("Could not load {}\n\n{e}", path.display()));
            false
        }
    }
}

// What a drop-down in the settings window is choosing; echoed back by ui.
const DROP_KB_PACK: u32 = 1;
const DROP_MOUSE_PACK: u32 = 2;
const DROP_MUTED_APPS: u32 = 3;
const DROP_APP_LIST: u32 = 4;
const DROP_APP_PACK: u32 = 5;
const DROP_CATALOG: u32 = 6;

/// "Creamy-Thock.zip" reads "Creamy Thock".
fn pack_label(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().replace(['-', '_'], " "))
        .unwrap_or_default()
}

/// The packs the installer puts in the `sounds` folder beside the exe.
fn bundled_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("sounds")))
}

/// The bundled packs and the user's own, one per file name, by name.
fn all_packs() -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut packs: Vec<PathBuf> = [bundled_dir(), crate::persist::user_packs_dir()]
        .into_iter()
        .flatten()
        .flat_map(|dir| std::fs::read_dir(dir).into_iter().flatten())
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")))
        .filter(|p| seen.insert(p.file_name().map(|n| n.to_string_lossy().to_lowercase())))
        .collect();
    packs.sort_by_key(|p| pack_label(p).to_lowercase());
    packs
}

/// The packs that define keyboard keys (or, for `mouse`, mouse buttons).
/// A pack whose config cannot be read is offered in both lists.
unsafe fn matching_packs(app: *mut App, mouse: bool) -> Vec<PathBuf> {
    all_packs()
        .into_iter()
        .filter(|p| {
            let (kb, ms) = *(*app)
                .kinds
                .entry(p.clone())
                .or_insert_with(|| pack::kinds(p).unwrap_or((true, true)));
            if mouse {
                ms
            } else {
                kb
            }
        })
        .collect()
}

/// Plays a sample of a pack without loading it as the keyboard or mouse pack.
unsafe fn preview(app: *mut App, path: PathBuf) {
    let cached = (*app)
        .preview
        .as_ref()
        .filter(|(p, _)| *p == path)
        .map(|(_, pack)| pack.clone());
    let pack = match cached {
        Some(pack) => pack,
        None => match pack::load(&path) {
            Ok(p) => {
                let pack = Arc::new(p);
                (*app).preview = Some((path, pack.clone()));
                pack
            }
            Err(_) => return,
        },
    };
    let _ = (*app).tx.send(Msg::Preview(pack));
}

/// The pack drop-down under "Keyboard pack" or "Mouse pack".
unsafe fn open_pack_dropdown(app: *mut App, mouse: bool) {
    let packs = matching_packs(app, mouse);
    let current = if mouse {
        (*app).mouse_pack_path.clone()
    } else {
        (*app).pack_path.clone()
    };
    // "No sound" first, then the packs, then "Browse…".
    let mut items = vec![ui::DropItem::new("No sound").checked(current.is_none())];
    for (i, p) in packs.iter().enumerate() {
        items.push(
            ui::DropItem::new(pack_label(p))
                .checked(current.as_ref() == Some(p))
                .separated(i == 0),
        );
    }
    items.push(ui::DropItem::new("Browse for a ZIP…").separated(true));
    (*app).drop_paths = std::iter::once(None)
        .chain(packs.into_iter().map(Some))
        .chain(std::iter::once(None))
        .collect();
    let (purpose, row) = if mouse {
        (DROP_MOUSE_PACK, "Mouse pack")
    } else {
        (DROP_KB_PACK, "Keyboard pack")
    };
    ui::open_dropdown(purpose, row, items, false);
}

/// Programs with a visible window now, plus `extra`, sorted, at most MAX_APPS.
unsafe fn app_choices(extra: Vec<String>) -> Vec<String> {
    let mut list: Vec<String> = Vec::new();
    EnumWindows(Some(collect_window), &mut list as *mut Vec<String> as LPARAM);
    for e in extra {
        if !list.contains(&e) {
            list.push(e);
        }
    }
    list.sort();
    list.truncate(MAX_APPS);
    list
}

unsafe extern "system" fn collect_window(window: HWND, list: LPARAM) -> BOOL {
    let list = &mut *(list as *mut Vec<String>);
    if IsWindowVisible(window) != 0
        && GetWindowTextLengthW(window) > 0
        && GetWindow(window, GW_OWNER).is_null()
    {
        if let Some(exe) = exe_of(window) {
            if exe != "clickity.exe" && !list.contains(&exe) {
                list.push(exe);
            }
        }
    }
    1
}

/// A checklist of open apps; ticked ones silence Clickity while in front.
unsafe fn open_muted_apps_dropdown(app: *mut App) {
    let apps = app_choices((*app).muted_apps.clone());
    let items = apps
        .iter()
        .map(|exe| ui::DropItem::new(exe.as_str()).checked((*app).muted_apps.contains(exe)))
        .collect();
    (*app).drop_apps = apps;
    ui::open_dropdown(DROP_MUTED_APPS, "Muted apps", items, true);
}

/// First step of a per-app pack: which app.
unsafe fn open_app_list_dropdown(app: *mut App) {
    let configured = (*app).app_packs.iter().map(|(e, _)| e.clone()).collect();
    let apps = app_choices(configured);
    let items = apps
        .iter()
        .map(|exe| {
            let own = (*app).app_packs.iter().find(|(e, _)| e == exe);
            ui::DropItem::new(exe.as_str())
                .checked(own.is_some())
                .detail(own.map(|(_, p)| pack_label(p)).unwrap_or_default())
        })
        .collect();
    (*app).drop_apps = apps;
    ui::open_dropdown(DROP_APP_LIST, "Per-app packs", items, false);
}

/// Second step: the keyboard pack for `exe`, or the default one.
unsafe fn open_app_pack_dropdown(app: *mut App, exe: String) {
    let packs = matching_packs(app, false);
    let current = (*app)
        .app_packs
        .iter()
        .find(|(e, _)| *e == exe)
        .map(|(_, p)| p.clone());
    let mut items =
        vec![ui::DropItem::new("Same as keyboard pack").checked(current.is_none())];
    for (i, p) in packs.iter().enumerate() {
        items.push(
            ui::DropItem::new(pack_label(p))
                .checked(current.as_ref() == Some(p))
                .separated(i == 0),
        );
    }
    (*app).drop_paths = std::iter::once(None)
        .chain(packs.into_iter().map(Some))
        .collect();
    (*app).pending_app = exe;
    ui::open_dropdown(DROP_APP_PACK, "Per-app packs", items, false);
}

unsafe fn save_app_lists(app: *const App) {
    crate::persist::save_setting("muted-apps", &(*app).muted_apps.join("\n"));
    let packs: String = (*app)
        .app_packs
        .iter()
        .map(|(exe, path)| format!("{exe}\t{}\n", path.display()))
        .collect();
    crate::persist::save_setting("app-packs", &packs);
}

/// A drop-down item was chosen (or, in a checklist, toggled).
unsafe fn drop_picked(window: HWND, app: *mut App, purpose: u32, index: usize) {
    match purpose {
        DROP_KB_PACK | DROP_MOUSE_PACK => {
            let mouse = purpose == DROP_MOUSE_PACK;
            if index == 0 {
                clear_pack(app, mouse);
                tray(window, &*app, NIM_MODIFY);
                return;
            }
            let path = match (&(*app).drop_paths).get(index) {
                Some(Some(path)) => Some(path.clone()),
                Some(None) => choose_zip(menu_owner(window)),
                None => None,
            };
            if let Some(path) = path {
                load_as(app, path, mouse);
                tray(window, &*app, NIM_MODIFY);
            }
        }
        DROP_MUTED_APPS => {
            let Some(exe) = (&(*app).drop_apps).get(index).cloned() else {
                return;
            };
            match (*app).muted_apps.iter().position(|e| *e == exe) {
                Some(at) => {
                    (*app).muted_apps.remove(at);
                }
                None => (*app).muted_apps.push(exe),
            }
            save_app_lists(app);
            apply_app_rules(app);
            sync_ui(app);
        }
        DROP_APP_LIST => {
            if let Some(exe) = (&(*app).drop_apps).get(index).cloned() {
                open_app_pack_dropdown(app, exe);
            }
        }
        DROP_APP_PACK => {
            let exe = (*app).pending_app.clone();
            let Some(choice) = (&(*app).drop_paths).get(index).cloned() else {
                return;
            };
            (*app).app_packs.retain(|(e, _)| *e != exe);
            if let Some(path) = choice {
                (*app).app_packs.push((exe, path));
            }
            save_app_lists(app);
            apply_app_rules(app);
            sync_ui(app);
        }
        DROP_CATALOG => {
            let Some((name, url)) = (&(*app).drop_catalog).get(index).cloned() else {
                return;
            };
            match crate::persist::user_packs_dir() {
                Some(dir) => {
                    ui::set_browse_status("Downloading…");
                    spawn_pack_download(window, url, dir.join(name));
                }
                None => message("Couldn't create the packs folder."),
            }
        }
        _ => {}
    }
}

/// The settings window when it is open (it owns pickers), else `window`.
unsafe fn menu_owner(window: HWND) -> HWND {
    let settings = ui::window();
    if settings.is_null() {
        window
    } else {
        settings
    }
}

/// Shows a native popup at the cursor (the tray menu) and returns the
/// chosen id, 0 for none.
unsafe fn track(owner: HWND, popup: HMENU) -> usize {
    let mut point = POINT { x: 0, y: 0 };
    GetCursorPos(&mut point);
    SetForegroundWindow(owner);
    let chosen = TrackPopupMenu(
        popup,
        TPM_RETURNCMD | TPM_RIGHTBUTTON,
        point.x,
        point.y,
        0,
        owner,
        null(),
    ) as usize;
    DestroyMenu(popup);
    chosen
}

/// Appends one native item per pack, ids from `base`, recorded for previews.
unsafe fn add_pack_items(
    app: *mut App,
    menu: HMENU,
    packs: &[PathBuf],
    current: Option<&PathBuf>,
    base: usize,
) {
    for (i, path) in packs.iter().enumerate() {
        let checked = if current == Some(path) { MF_CHECKED } else { 0 };
        AppendMenuW(
            menu,
            MF_STRING | checked,
            base + i,
            wide(pack_label(path)).as_ptr(),
        );
        (*app).menu_items.push((base + i, path.clone()));
    }
}

/// The lower-case file name of the program that owns `window`.
unsafe fn exe_of(window: HWND) -> Option<String> {
    let mut pid = 0u32;
    GetWindowThreadProcessId(window, &mut pid);
    if pid == 0 {
        return None;
    }
    let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if process.is_null() {
        return None;
    }
    let mut buf = [0u16; 1024];
    let mut size = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut size)
        != 0;
    CloseHandle(process);
    if !ok {
        return None;
    }
    let path = PathBuf::from(OsString::from_wide(&buf[..size as usize]));
    Some(path.file_name()?.to_string_lossy().to_lowercase())
}

unsafe extern "system" fn foreground_changed(
    _hook: HWINEVENTHOOK,
    _event: u32,
    window: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    let main = MAIN_WINDOW.load(Ordering::Relaxed) as HWND;
    let app = GetWindowLongPtrW(main, GWLP_USERDATA) as *mut App;
    if app.is_null() || window.is_null() {
        return;
    }
    if let Some(exe) = exe_of(window) {
        (*app).foreground = exe;
        apply_app_rules(app);
    }
}

/// Mutes while a listed app is in front, and plays the app's own keyboard
/// pack while it is, else the chosen one.
unsafe fn apply_app_rules(app: *mut App) {
    let exe = (*app).foreground.clone();
    APP_MUTED.store((*app).muted_apps.contains(&exe), Ordering::Relaxed);
    let own = (*app)
        .app_packs
        .iter()
        .find(|(e, _)| *e == exe)
        .map(|(_, p)| p.clone());
    let own_pack = own.and_then(|path| {
        if let Some(p) = (*app).app_pack_cache.get(&path) {
            return Some((path, p.clone()));
        }
        let p = Arc::new(pack::load(&path).ok()?);
        (*app).app_pack_cache.insert(path.clone(), p.clone());
        Some((path, p))
    });
    let (want, pack) = match own_pack {
        Some((path, p)) => (Some(path), Some(p)),
        None => ((*app).pack_path.clone(), (*app).kb_pack.clone()),
    };
    if want == (*app).active_kb {
        return;
    }
    match pack {
        Some(pack) => {
            let _ = (*app).tx.send(Msg::LoadKb(pack));
            (*app).active_kb = want;
        }
        // Keyboard sounds are off and this app has no pack of its own.
        None if want.is_none() => {
            let _ = (*app).tx.send(Msg::Clear { mouse: false });
            (*app).active_kb = None;
        }
        None => {}
    }
}

/// Turns keyboard (or mouse) sounds off, and remembers it.
unsafe fn clear_pack(app: *mut App, mouse: bool) {
    crate::persist::forget(mouse);
    if mouse {
        (*app).mouse_pack_name.clear();
        (*app).mouse_pack_path = None;
        let _ = (*app).tx.send(Msg::Clear { mouse: true });
        ui::set_mouse_pack("", None);
    } else {
        (*app).pack_name.clear();
        (*app).pack_path = None;
        (*app).kb_pack = None;
        // Sends Clear unless the app in front has a pack of its own.
        (*app).active_kb = Some(PathBuf::new());
        ui::set_keyboard_pack("", None);
        apply_app_rules(app);
    }
}

/// Copies dropped zips into the user's packs folder and loads the last one.
unsafe fn import_packs(app: *mut App, paths: Vec<PathBuf>) {
    let zips: Vec<PathBuf> = paths
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")))
        .collect();
    if zips.is_empty() {
        return message("Drop a sound pack .zip file to add it.");
    }
    let Some(dir) = crate::persist::user_packs_dir() else {
        return message("Couldn't create the packs folder.");
    };
    let mut last = None;
    for path in zips {
        if let Err(e) = pack::kinds(&path) {
            message(&format!("{} is not a sound pack.\n\n{e}", path.display()));
            continue;
        }
        let Some(name) = path.file_name() else { continue };
        let dest = dir.join(name);
        if dest != path && std::fs::copy(&path, &dest).is_err() {
            message(&format!("Could not copy {}.", path.display()));
            continue;
        }
        (*app).kinds.remove(&dest);
        last = Some(dest);
    }
    if let Some(dest) = last {
        load_auto(app, dest);
    }
}

/// Parses the GitHub contents listing into (file name, download URL) for
/// each zip, refusing names that could leave the packs folder.
pub(crate) fn parse_catalog(body: &str) -> Vec<(String, String)> {
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(body)
    else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let name = item.get("name")?.as_str()?;
            let url = item.get("download_url")?.as_str()?;
            let safe = name.to_ascii_lowercase().ends_with(".zip")
                && !name.contains(['/', '\\', ':'])
                && !name.starts_with('.')
                && url.starts_with("https://");
            safe.then(|| (name.to_string(), url.to_string()))
        })
        .collect()
}

fn spawn_catalog_fetch(window: HWND) {
    if BROWSING.swap(true, Ordering::Relaxed) {
        return;
    }
    let window = window as usize;
    std::thread::spawn(move || {
        let list = unsafe { github_api(CATALOG_API) }.map(|b| parse_catalog(&b));
        let ok = list.as_ref().is_some_and(|l| !l.is_empty());
        let boxed = Box::new(list.unwrap_or_default());
        unsafe {
            PostMessageW(
                window as HWND,
                WM_CATALOG,
                ok as WPARAM,
                Box::into_raw(boxed) as LPARAM,
            );
        }
        BROWSING.store(false, Ordering::Relaxed);
    });
}

fn spawn_pack_download(window: HWND, url: String, dest: PathBuf) {
    let window = window as usize;
    std::thread::spawn(move || {
        let ok = unsafe { download_asset(&url, &dest) };
        unsafe {
            PostMessageW(
                window as HWND,
                WM_PACK_DOWNLOADED,
                ok as WPARAM,
                Box::into_raw(Box::new(dest)) as LPARAM,
            );
        }
    });
}

/// Counts one key press for the daily total and the typing speed. Runs on
/// the hook thread: atomics only.
fn count_key() {
    let now = now_unix();
    let i = (now % 60) as usize;
    if MINUTE_SECS[i].swap(now, Ordering::Relaxed) != now {
        MINUTE_KEYS[i].store(0, Ordering::Relaxed);
    }
    MINUTE_KEYS[i].fetch_add(1, Ordering::Relaxed);
    TODAY_KEYS.fetch_add(1, Ordering::Relaxed);
}

/// Today's local date, "YYYY-MM-DD".
fn today() -> String {
    let mut t: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut t) };
    format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay)
}

/// Days since 1970-01-01 for a "YYYY-MM-DD" date.
pub(crate) fn day_number(date: &str) -> Option<i64> {
    let mut parts = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, d) = (parts.next()??, parts.next()??, parts.next()??);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Moves the pending presses into the saved day counts and saves them.
unsafe fn roll_stats(app: *mut App) {
    let keys = TODAY_KEYS.swap(0, Ordering::Relaxed);
    let day = (*app).stats_day.clone();
    let now = today();
    if keys == 0 && now == day {
        return;
    }
    if keys > 0 {
        match (*app).stats.iter_mut().find(|(d, _)| *d == day) {
            Some((_, n)) => *n = n.saturating_add(keys),
            None => (*app).stats.push((day, keys)),
        }
    }
    (*app).stats_day = now;
    let text: String = (*app)
        .stats
        .iter()
        .map(|(d, n)| format!("{d} {n}\n"))
        .collect();
    crate::persist::save_setting("stats", &text);
}

/// Typing numbers for the stats page.
pub unsafe fn stats() -> ui::Stats {
    let main = MAIN_WINDOW.load(Ordering::Relaxed) as HWND;
    let app = GetWindowLongPtrW(main, GWLP_USERDATA) as *const App;
    let mut s = ui::Stats::default();
    if app.is_null() {
        return s;
    }
    let today_name = &(*app).stats_day;
    let today_num = day_number(today_name).unwrap_or(0);
    for (day, n) in &(*app).stats {
        s.total += *n as u64;
        if day == today_name {
            s.today += *n;
        }
        if day_number(day).is_some_and(|d| d > today_num - 7) {
            s.week += *n;
        }
        if *n > s.best {
            s.best = *n;
            s.best_day = day.clone();
        }
    }
    let pending = TODAY_KEYS.load(Ordering::Relaxed);
    s.today += pending;
    s.week += pending;
    s.total += pending as u64;
    if s.today > s.best {
        s.best = s.today;
        s.best_day = today_name.clone();
    }
    let now = now_unix();
    let recent: u32 = (0..60)
        .filter(|&i| now.saturating_sub(MINUTE_SECS[i].load(Ordering::Relaxed)) < 60)
        .map(|i| MINUTE_KEYS[i].load(Ordering::Relaxed))
        .sum();
    s.wpm = recent / 5;
    s
}

fn setting_u32(name: &str) -> Option<u32> {
    crate::persist::setting(name)?.trim().parse().ok()
}

fn setting_on(name: &str) -> bool {
    crate::persist::setting(name).is_some_and(|v| v.trim() == "1")
}

/// Restores the saved sound options, app lists and typing history.
unsafe fn load_settings(app: *mut App) {
    if let Some(v) = setting_u32("volume") {
        VOLUME.store(v.min(200), Ordering::Relaxed);
    }
    let mouse = setting_u32("mouse-volume").unwrap_or(VOLUME.load(Ordering::Relaxed));
    MOUSE_VOLUME.store(mouse.min(200), Ordering::Relaxed);
    PITCH_VARIATION.store(setting_on("pitch"), Ordering::Relaxed);
    SYNTH_RELEASE.store(setting_on("release"), Ordering::Relaxed);
    let text = |name: &str| crate::persist::setting(name).unwrap_or_default();
    (*app).muted_apps = text("muted-apps")
        .lines()
        .map(|l| l.trim().to_lowercase())
        .filter(|l| !l.is_empty())
        .collect();
    (*app).app_packs = text("app-packs")
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(exe, path)| (exe.trim().to_lowercase(), PathBuf::from(path.trim())))
        .filter(|(_, path)| path.is_file())
        .collect();
    (*app).stats = text("stats")
        .lines()
        .filter_map(|l| l.split_once(' '))
        .filter_map(|(day, n)| Some((day.to_string(), n.trim().parse().ok()?)))
        .collect();
}

fn save_sound_settings() {
    let save = crate::persist::save_setting;
    save("volume", &VOLUME.load(Ordering::Relaxed).to_string());
    save("mouse-volume", &MOUSE_VOLUME.load(Ordering::Relaxed).to_string());
    save("pitch", if PITCH_VARIATION.load(Ordering::Relaxed) { "1" } else { "0" });
    save("release", if SYNTH_RELEASE.load(Ordering::Relaxed) { "1" } else { "0" });
}

/// True while key sounds should stay silent.
fn silent() -> bool {
    MUTED.load(Ordering::Relaxed) || APP_MUTED.load(Ordering::Relaxed)
}

unsafe fn toggle_mute(window: HWND, app: *mut App) {
    MUTED.fetch_xor(true, Ordering::Relaxed);
    sync_ui(app);
    tray(window, &*app, NIM_MODIFY);
}

unsafe fn choose_zip(owner: HWND) -> Option<PathBuf> {
    let mut file = [0u16; 2048];
    let filter: Vec<u16> = "Sound pack (*.zip)\0*.zip\0\0".encode_utf16().collect();
    let mut dialog: OPENFILENAMEW = std::mem::zeroed();
    dialog.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    dialog.hwndOwner = owner;
    dialog.lpstrFilter = filter.as_ptr();
    dialog.lpstrFile = file.as_mut_ptr();
    dialog.nMaxFile = file.len() as u32;
    dialog.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    SetForegroundWindow(owner);
    if GetOpenFileNameW(&mut dialog) == 0 {
        return None;
    }
    let len = file.iter().position(|&c| c == 0)?;
    Some(OsString::from_wide(&file[..len]).into())
}

unsafe fn starts_with_windows() -> bool {
    RegGetValueW(
        HKEY_CURRENT_USER,
        wide(RUN_KEY).as_ptr(),
        wide("keythock").as_ptr(),
        RRF_RT_REG_SZ,
        null_mut(),
        null_mut(),
        null_mut(),
    ) == ERROR_SUCCESS
}

unsafe fn set_start_with_windows(on: bool) {
    let (key, name) = (wide(RUN_KEY), wide("keythock"));
    if on {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let mut command = OsString::from("\"");
        command.push(exe);
        command.push("\" ");
        command.push(BACKGROUND_ARG);
        let value = wide(command);
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            REG_SZ,
            value.as_ptr().cast(),
            (value.len() * 2) as u32,
        );
    } else {
        RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr());
    }
}

unsafe fn tray(window: HWND, app: &App, action: u32) {
    let mut data: NOTIFYICONDATAW = std::mem::zeroed();
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = window;
    data.uID = 1;
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = WM_TRAY;
    data.hIcon = app_icon();
    let name: &str = if !app.pack_name.is_empty() {
        &app.pack_name
    } else if !app.mouse_pack_name.is_empty() {
        &app.mouse_pack_name
    } else {
        "no sound pack"
    };
    let tip = format!(
        "Clickity - {name}{}{}",
        if MUTED.load(Ordering::Relaxed) {
            " (muted)"
        } else {
            ""
        },
        if app.update_version.is_empty() {
            ""
        } else {
            " (update available)"
        }
    );
    for (d, s) in data.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
        *d = s;
    }
    Shell_NotifyIconW(action, &data);
}

pub unsafe fn app_icon() -> HICON {
    // MAKEINTRESOURCE(1): the icon resource id, not a real pointer, so the
    // dangling-pointer lint does not apply.
    #[allow(clippy::manual_dangling_ptr)]
    let id = 1usize as *const u16;
    LoadIconW(GetModuleHandleW(null()), id)
}

unsafe fn menu(window: HWND, app: *mut App) {
    let popup = CreatePopupMenu();
    let item = |m: HMENU, id: usize, text: &str, checked: bool| {
        AppendMenuW(
            m,
            MF_STRING | if checked { MF_CHECKED } else { 0 },
            id,
            wide(text).as_ptr(),
        );
    };
    item(popup, ID_WINDOW, "Open Clickity", false);
    // Pack submenus; hovering a pack previews it (WM_MENUSELECT).
    for (mouse, label, base, browse, off) in [
        (false, "Keyboard pack", ID_KB_PACK, ID_OPEN, ID_KB_OFF),
        (true, "Mouse pack", ID_MOUSE_PACK, ID_OPEN_MOUSE, ID_MOUSE_OFF),
    ] {
        let packs = matching_packs(app, mouse);
        let packs = &packs[..packs.len().min(PACK_IDS)];
        let current = if mouse {
            (*app).mouse_pack_path.clone()
        } else {
            (*app).pack_path.clone()
        };
        let sub = CreatePopupMenu();
        item(sub, off, "No sound", current.is_none());
        AppendMenuW(sub, MF_SEPARATOR, 0, null());
        add_pack_items(app, sub, packs, current.as_ref(), base);
        if !packs.is_empty() {
            AppendMenuW(sub, MF_SEPARATOR, 0, null());
        }
        item(sub, browse, "Browse for a ZIP…", false);
        AppendMenuW(popup, MF_POPUP, sub as usize, wide(label).as_ptr());
    }
    item(popup, ID_MUTE, "Mute\tCtrl+Alt+M", MUTED.load(Ordering::Relaxed));
    let volumes = CreatePopupMenu();
    let current = VOLUME.load(Ordering::Relaxed);
    for v in [10, 25, 40, 55, 70, 85, 100, 150, 200] {
        item(
            volumes,
            ID_VOLUME + v,
            &format!("{v}%"),
            current == v as u32,
        );
    }
    AppendMenuW(popup, MF_POPUP, volumes as usize, wide("Keyboard volume").as_ptr());
    item(
        popup,
        ID_STARTUP,
        "Start with Windows",
        starts_with_windows(),
    );
    AppendMenuW(popup, MF_SEPARATOR, 0, null());
    item(popup, ID_QUIT, "Quit", false);
    let chosen = track(window, popup);
    let picked = (*app)
        .menu_items
        .iter()
        .find(|(id, _)| *id == chosen)
        .map(|(_, path)| path.clone());
    (*app).menu_items.clear();
    (*app).previewed = 0;
    if let Some(path) = picked {
        load_as(app, path, chosen >= ID_MOUSE_PACK);
        sync_ui(app);
        tray(window, &*app, NIM_MODIFY);
        return;
    }
    match chosen {
        ID_KB_OFF | ID_MOUSE_OFF => clear_pack(app, chosen == ID_MOUSE_OFF),
        ID_OPEN => {
            if let Some(path) = choose_zip(window) {
                load_as(app, path, false);
            }
        }
        ID_OPEN_MOUSE => {
            if let Some(path) = choose_zip(window) {
                load_as(app, path, true);
            }
        }
        ID_MUTE => {
            MUTED.fetch_xor(true, Ordering::Relaxed);
        }
        ID_WINDOW => {
            sync_ui(app);
            ui::show(window);
        }
        ID_STARTUP => set_start_with_windows(!starts_with_windows()),
        ID_QUIT => {
            DestroyWindow(window);
            return;
        }
        v if (ID_VOLUME..ID_VOLUME + 201).contains(&v) => {
            VOLUME.store((v - ID_VOLUME) as u32, Ordering::Relaxed);
            save_sound_settings();
        }
        _ => return,
    }
    sync_ui(app);
    tray(window, &*app, NIM_MODIFY);
}

/// Longer than any auto-repeat delay: a key "held" without a repeat for this
/// long lost its release (for example behind Win+L).
const STALE_MS: u32 = 1200;

/// When each held key last reported "down"; used only on the hook thread.
static mut HELD: [Option<u32>; 256] = [None; 256];

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        key_event(&*(lparam as *const KBDLLHOOKSTRUCT));
    }
    CallNextHookEx(null_mut(), code, wparam, lparam)
}

unsafe fn key_event(k: &KBDLLHOOKSTRUCT) {
    // Scan codes above 0xFF are the fake Shift/Ctrl sent around some keys.
    if k.scanCode == 0 || k.scanCode > 0xff {
        return;
    }
    let mut code = (k.scanCode & 0x7f) as u8;
    let mut extended = k.flags & LLKHF_EXTENDED != 0;
    match k.vkCode {
        0x13 => (code, extended) = (0x45, true),  // Pause
        0x90 => (code, extended) = (0x45, false), // Num Lock
        0xA1 => extended = false,                 // right Shift
        _ if extended && (code == 0x2a || code == 0x36) => return,
        _ => {}
    }
    let key = code | if extended { 128 } else { 0 };
    let pressed = k.flags & LLKHF_UP == 0;
    let held = &mut (*std::ptr::addr_of_mut!(HELD))[key as usize];
    let repeat = pressed && held.is_some_and(|t| k.time.wrapping_sub(t) < STALE_MS);
    *held = pressed.then_some(k.time);
    if pressed && !repeat {
        count_key();
    }
    if !repeat && !silent() {
        if let Some(tx) = KEYS.get() {
            let _ = tx.send(Msg::Key { key, pressed });
        }
    }
}

unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let (key, pressed) = match wparam as u32 {
            WM_LBUTTONDOWN => (keys::MOUSE_LEFT, true),
            WM_LBUTTONUP => (keys::MOUSE_LEFT, false),
            WM_RBUTTONDOWN => (keys::MOUSE_RIGHT, true),
            WM_RBUTTONUP => (keys::MOUSE_RIGHT, false),
            WM_MBUTTONDOWN => (keys::MOUSE_MIDDLE, true),
            WM_MBUTTONUP => (keys::MOUSE_MIDDLE, false),
            _ => return CallNextHookEx(null_mut(), code, wparam, lparam),
        };
        if !silent() {
            if let Some(tx) = KEYS.get() {
                let _ = tx.send(Msg::Key { key, pressed });
            }
        }
    }
    CallNextHookEx(null_mut(), code, wparam, lparam)
}

/// The mouse hook gets its own thread, like the keyboard hook.
fn start_mouse_hook() {
    std::thread::spawn(|| unsafe {
        let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), GetModuleHandleW(null()), 0);
        if hook.is_null() {
            return;
        }
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {}
    });
}

/// The hook gets its own thread so that loading a pack never delays typing.
fn start_keyboard_hook() {
    std::thread::spawn(|| unsafe {
        let hook = SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(keyboard_hook),
            GetModuleHandleW(null()),
            0,
        );
        if hook.is_null() {
            return message("Could not listen to the keyboard.");
        }
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {}
    });
}

unsafe extern "system" fn window_proc(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let app = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut App;
    if app.is_null() {
        return DefWindowProcW(window, msg, wparam, lparam);
    }
    match msg {
        WM_CHOOSE | WM_CHOOSE_MOUSE => {
            open_pack_dropdown(app, msg == WM_CHOOSE_MOUSE);
            return 0;
        }
        WM_CHOOSE_MUTED_APPS => {
            open_muted_apps_dropdown(app);
            return 0;
        }
        WM_CHOOSE_APP_PACKS => {
            open_app_list_dropdown(app);
            return 0;
        }
        // wparam: item index; lparam: what the drop-down was choosing.
        WM_DROP_PICK => {
            drop_picked(window, app, lparam as u32, wparam);
            return 0;
        }
        WM_DROP_HOVER => {
            if matches!(lparam as u32, DROP_KB_PACK | DROP_MOUSE_PACK | DROP_APP_PACK) {
                if let Some(Some(path)) = (&(*app).drop_paths).get(wparam).cloned() {
                    preview(app, path);
                }
            }
            return 0;
        }
        // Hovering a pack in the tray menu previews it.
        WM_MENUSELECT => {
            let id = wparam & 0xffff;
            let flags = ((wparam >> 16) & 0xffff) as u32;
            if flags & MF_POPUP == 0 && id != (*app).previewed {
                (*app).previewed = id;
                let path = (*app)
                    .menu_items
                    .iter()
                    .find(|(i, _)| *i == id)
                    .map(|(_, p)| p.clone());
                if let Some(path) = path {
                    preview(app, path);
                }
            }
            return 0;
        }
        WM_BROWSE_PACKS => {
            ui::set_browse_status("Loading the pack list…");
            spawn_catalog_fetch(window);
            return 0;
        }
        WM_CATALOG => {
            let list = *Box::from_raw(lparam as *mut Vec<(String, String)>);
            ui::set_browse_status("");
            if wparam == 0 {
                message("Couldn't load the pack list from GitHub. Check your connection and try again.");
                return 0;
            }
            let installed: HashSet<String> = all_packs()
                .iter()
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()))
                .collect();
            let items = list
                .iter()
                .map(|(name, _)| {
                    let item = ui::DropItem::new(pack_label(Path::new(name)));
                    if installed.contains(&name.to_lowercase()) {
                        item.checked(true).detail("installed").disabled()
                    } else {
                        item.detail("download")
                    }
                })
                .collect();
            (*app).drop_catalog = list;
            ui::open_dropdown(DROP_CATALOG, "Get more packs", items, false);
            return 0;
        }
        WM_PACK_DOWNLOADED => {
            let dest = *Box::from_raw(lparam as *mut PathBuf);
            ui::set_browse_status("");
            if wparam == 0 {
                message("The pack could not be downloaded. Check your connection and try again.");
            } else if load_auto(app, dest.clone()) {
                tray(window, &*app, NIM_MODIFY);
            } else {
                let _ = std::fs::remove_file(&dest);
            }
            return 0;
        }
        WM_IMPORT => {
            let paths = *Box::from_raw(lparam as *mut Vec<PathBuf>);
            import_packs(app, paths);
            tray(window, &*app, NIM_MODIFY);
            return 0;
        }
        WM_HOTKEY if wparam as i32 == HOTKEY_MUTE => {
            toggle_mute(window, app);
            return 0;
        }
        WM_TIMER if wparam == TIMER_STATS => {
            roll_stats(app);
            return 0;
        }
        // Windows is signing out or restarting: keep today's count.
        WM_ENDSESSION if wparam != 0 => {
            roll_stats(app);
            return 0;
        }
        WM_SHOW => {
            sync_ui(app);
            ui::show(window);
            return 0;
        }
        WM_TOGGLE_MUTE => {
            toggle_mute(window, app);
            return 0;
        }
        WM_TOGGLE_STARTUP => {
            set_start_with_windows(!starts_with_windows());
            sync_ui(app);
            return 0;
        }
        WM_VOLUME => {
            VOLUME.store((wparam as u32).min(200), Ordering::Relaxed);
            save_sound_settings();
            sync_ui(app);
            return 0;
        }
        WM_MOUSE_VOLUME => {
            MOUSE_VOLUME.store((wparam as u32).min(200), Ordering::Relaxed);
            save_sound_settings();
            sync_ui(app);
            return 0;
        }
        WM_TOGGLE_PITCH => {
            PITCH_VARIATION.fetch_xor(true, Ordering::Relaxed);
            save_sound_settings();
            sync_ui(app);
            return 0;
        }
        WM_TOGGLE_RELEASE => {
            SYNTH_RELEASE.fetch_xor(true, Ordering::Relaxed);
            save_sound_settings();
            sync_ui(app);
            return 0;
        }
        WM_TOGGLE_AUTO_UPDATE => {
            (*app).auto_update = !(*app).auto_update;
            AUTO_UPDATE.store((*app).auto_update, Ordering::Relaxed);
            sync_ui(app);
            if (*app).auto_update && check_is_due((*app).last_check) {
                ui::set_update_checking();
                spawn_update_check(window);
            }
            return 0;
        }
        WM_CHECK_UPDATE => {
            ui::set_update_checking();
            spawn_update_check(window);
            return 0;
        }
        WM_DOWNLOAD_UPDATE => {
            let url = (*app).update_url.clone();
            let version = (*app).update_version.clone();
            if !url.is_empty() && !version.is_empty() {
                ui::set_update_checking();
                spawn_update_download(window, url, version);
            }
            return 0;
        }
        WM_UPDATE_DONE => {
            if wparam != 0 {
                // Silent-install the downloaded setup, then quit so Inno
                // Setup can replace our files (the app holds them open).
                let dest = update_installer_path(&(*app).update_version.clone());
                ShellExecuteW(
                    null_mut(),
                    wide("open").as_ptr(),
                    wide(dest.as_os_str()).as_ptr(),
                    wide("/SILENT /SUPPRESSMSGBOXES /NORESTART").as_ptr(),
                    null(),
                    SW_SHOWNORMAL,
                );
                DestroyWindow(window);
            } else {
                let version = (*app).update_version.clone();
                let url = (*app).update_url.clone();
                let last = (*app).last_check;
                ui::set_update(3, &version, &url, last);
                message("The update could not be downloaded. Your browser will open the download page instead.");
                ShellExecuteW(
                    null_mut(),
                    wide("open").as_ptr(),
                    wide(url.as_str()).as_ptr(),
                    null(),
                    null(),
                    SW_SHOWNORMAL,
                );
            }
            return 0;
        }
        WM_UPDATE_RESULT => {
            let payload = Box::from_raw(lparam as *mut String);
            (*app).last_check = now_unix();
            match wparam {
                2 => {
                    let mut parts = payload.splitn(2, '\n');
                    let version = parts.next().unwrap_or_default().to_string();
                    let url = parts.next().unwrap_or_default().to_string();
                    let is_new = (*app).update_version != version;
                    (*app).update_version = version.clone();
                    (*app).update_url = url;
                    ui::set_update(
                        3,
                        &(*app).update_version,
                        &(*app).update_url,
                        (*app).last_check,
                    );
                    if is_new {
                        balloon(
                            window,
                            &format!("Clickity {version} is ready. Open Clickity to download it."),
                        );
                    }
                    tray(window, &*app, NIM_MODIFY);
                }
                1 => {
                    (*app).update_version.clear();
                    (*app).update_url.clear();
                    ui::set_update(2, "", "", (*app).last_check);
                    tray(window, &*app, NIM_MODIFY);
                }
                _ => {
                    let known = (*app).update_version.clone();
                    if known.is_empty() {
                        ui::set_update(4, "", "", (*app).last_check);
                    } else {
                        ui::set_update(
                            3,
                            &(*app).update_version,
                            &(*app).update_url,
                            (*app).last_check,
                        );
                    }
                }
            }
            return 0;
        }
        WM_TRAY => {
            if matches!(lparam as u32, WM_LBUTTONUP | WM_RBUTTONUP) {
                menu(window, app);
            }
            return 0;
        }
        WM_COPYDATA => {
            // A second instance sends its pack path this way: the sender
            // blocks in SendMessage, so its buffer is valid during the call.
            let data = &*(lparam as *const COPYDATASTRUCT);
            let units =
                std::slice::from_raw_parts(data.lpData.cast::<u16>(), data.cbData as usize / 2);
            let path = PathBuf::from(OsString::from_wide(units));
            load_auto(app, path);
            tray(window, &*app, NIM_MODIFY);
            return 0;
        }
        WM_DESTROY => {
            roll_stats(app);
            tray(window, &*app, NIM_DELETE);
            PostQuitMessage(0);
            return 0;
        }
        // Explorer restarted: put the icon back.
        m if m == (*app).taskbar_created => tray(window, &*app, NIM_ADD),
        _ => {}
    }
    DefWindowProcW(window, msg, wparam, lparam)
}

pub fn run() {
    // A zip passed on the command line (or dropped onto the .exe).
    let background = std::env::args_os().any(|a| a == BACKGROUND_ARG);
    let argument = std::env::args_os()
        .skip(1)
        .find(|a| a != BACKGROUND_ARG)
        .map(PathBuf::from)
        .map(|p| std::path::absolute(&p).unwrap_or(p));
    unsafe {
        SetProcessDPIAware();
        let class = wide(CLASS);
        CreateMutexW(null(), 0, wide("Local\\keythock-single-instance").as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let other = FindWindowW(class.as_ptr(), null());
            match argument {
                Some(path) if !other.is_null() => {
                    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
                    let data = COPYDATASTRUCT {
                        dwData: 0,
                        cbData: (units.len() * 2) as u32,
                        lpData: units.as_ptr().cast_mut().cast::<std::ffi::c_void>(),
                    };
                    let _ = SendMessageW(
                        other,
                        WM_COPYDATA,
                        0,
                        &data as *const COPYDATASTRUCT as LPARAM,
                    );
                }
                _ => {
                    PostMessageW(other, WM_SHOW, 0, 0);
                }
            }
            return;
        }

        let instance = GetModuleHandleW(null());
        if app_icon().is_null() {
            return message("Could not load the Clickity application icon.");
        }
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(window_proc);
        wc.hInstance = instance;
        wc.hIcon = app_icon();
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc);
        // A normal window that is never shown.
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if window.is_null() {
            return message("Could not create the window.");
        }

        let tx = audio::start();
        let _ = KEYS.set(tx.clone());
        let app = Box::into_raw(Box::new(App {
            tx,
            pack_path: None,
            pack_name: String::new(),
            mouse_pack_path: None,
            mouse_pack_name: String::new(),
            taskbar_created: RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
            last_check: 0,
            auto_update: true,
            update_version: String::new(),
            update_url: String::new(),
            kb_pack: None,
            active_kb: None,
            app_pack_cache: HashMap::new(),
            kinds: HashMap::new(),
            preview: None,
            menu_items: Vec::new(),
            previewed: 0,
            muted_apps: Vec::new(),
            app_packs: Vec::new(),
            foreground: String::new(),
            hotkey_ok: false,
            stats_day: today(),
            stats: Vec::new(),
            drop_paths: Vec::new(),
            drop_apps: Vec::new(),
            drop_catalog: Vec::new(),
            pending_app: String::new(),
        }));
        SetWindowLongPtrW(window, GWLP_USERDATA, app as isize);
        MAIN_WINDOW.store(window as usize, Ordering::Relaxed);
        load_settings(app);
        (*app).hotkey_ok = RegisterHotKey(
            window,
            HOTKEY_MUTE,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            'M' as u32,
        ) != 0;
        SetTimer(window, TIMER_STATS, STATS_EVERY_MS, None);
        tray(window, &*app, NIM_ADD);

        // Entries written by older versions lack the flag: rewrite them.
        if starts_with_windows() {
            set_start_with_windows(true);
        }
        if let Some(path) = argument {
            load_auto(app, path);
        } else {
            // Relaunched after a quit: reload the packs chosen last time.
            if let Some(path) = crate::persist::keyboard_pack() {
                let _ = load_as(app, path, false);
            }
            if let Some(path) = crate::persist::mouse_pack() {
                let _ = load_as(app, path, true);
            }
        }
        // Follow the app in front for muted apps and per-app packs.
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            null_mut(),
            Some(foreground_changed),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        if let Some(exe) = exe_of(GetForegroundWindow()) {
            (*app).foreground = exe;
            apply_app_rules(app);
        }
        tray(window, &*app, NIM_MODIFY);
        // A sign-in start stays in the tray once the remembered pack is
        // back; with nothing to play, open the window so a pack can be chosen.
        sync_ui(app);
        // Sounds deliberately turned off count as a choice.
        let nothing_loaded = (*app).pack_path.is_none()
            && (*app).mouse_pack_path.is_none()
            && !crate::persist::has_choice();
        if !background || nothing_loaded {
            ui::show(window);
        }
        start_keyboard_hook();
        start_mouse_hook();

        // One check per run at startup (nothing is persisted), then one
        // a day from the poller thread while Clickity stays running.
        if (*app).auto_update && check_is_due((*app).last_check) {
            ui::set_update_checking();
            spawn_update_check(window);
        }
        spawn_daily_poller(window);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
