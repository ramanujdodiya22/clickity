//! Windows front end: a tray icon, the window, and a low-level keyboard hook.
//! The hook also sees keys Windows keeps for itself, such as Tab in Alt+Tab.

use crate::audio::{self, Msg, VOLUME};
use crate::{keys, pack, ui};
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc::Sender, Arc, OnceLock};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Controls::Dialogs::*;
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
const RELEASES_API: &str = "/repos/frypan05/clickity/releases/latest";

static KEYS: OnceLock<Sender<Msg>> = OnceLock::new();
static MUTED: AtomicBool = AtomicBool::new(false);
static CHECKING: AtomicBool = AtomicBool::new(false);
static DOWNLOADING: AtomicBool = AtomicBool::new(false);
static AUTO_UPDATE: AtomicBool = AtomicBool::new(true);
const ID_OPEN: usize = 1;
const ID_OPEN_MOUSE: usize = 6;
const ID_MUTE: usize = 2;
const ID_STARTUP: usize = 3;
const ID_QUIT: usize = 4;
const ID_VOLUME: usize = 1000; // + percent
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
/// Passed by the Run entry so a sign-in start stays in the tray.
const BACKGROUND_ARG: &str = "--background";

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
    ui::sync(
        MUTED.load(Ordering::Relaxed),
        starts_with_windows(),
        VOLUME.load(Ordering::Relaxed),
        (*app).auto_update,
        (*app).last_check,
    );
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
    let path = wide(RELEASES_API);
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
    parse_release_json(&String::from_utf8_lossy(&body))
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
        let _ = (*app).tx.send(Msg::LoadKb(Arc::new(p)));
        (*app).pack_path = Some(path.clone());
        crate::persist::remember_keyboard(&path);
        ui::set_keyboard_pack(&(*app).pack_name, Some(&path));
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

/// The packs the installer puts in the `sounds` folder beside the exe.
fn bundled_packs() -> Vec<PathBuf> {
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("sounds")))
    else {
        return Vec::new();
    };
    let mut packs: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")))
        .collect();
    packs.sort();
    packs
}

/// A drop-down at the cursor: the bundled packs, then "Browse…" for any
/// other zip. `current` is ticked.
unsafe fn pick_pack(owner: HWND, current: Option<&PathBuf>) -> Option<PathBuf> {
    const ID_BROWSE: usize = 1;
    const ID_FIRST_PACK: usize = 2;
    let packs = bundled_packs();
    let popup = CreatePopupMenu();
    for (i, path) in packs.iter().enumerate() {
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().replace(['-', '_'], " "))
            .unwrap_or_default();
        let checked = if current == Some(path) { MF_CHECKED } else { 0 };
        AppendMenuW(
            popup,
            MF_STRING | checked,
            ID_FIRST_PACK + i,
            wide(name).as_ptr(),
        );
    }
    if !packs.is_empty() {
        AppendMenuW(popup, MF_SEPARATOR, 0, null());
    }
    AppendMenuW(popup, MF_STRING, ID_BROWSE, wide("Browse for a ZIP…").as_ptr());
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
    match chosen {
        ID_BROWSE => choose_zip(owner),
        n if n >= ID_FIRST_PACK => packs.into_iter().nth(n - ID_FIRST_PACK),
        _ => None,
    }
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
    item(popup, ID_OPEN, "Open keyboard pack (.zip)...", false);
    item(popup, ID_OPEN_MOUSE, "Open mouse pack (.zip)...", false);
    item(popup, ID_MUTE, "Mute", MUTED.load(Ordering::Relaxed));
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
    AppendMenuW(popup, MF_POPUP, volumes as usize, wide("Volume").as_ptr());
    item(
        popup,
        ID_STARTUP,
        "Start with Windows",
        starts_with_windows(),
    );
    AppendMenuW(popup, MF_SEPARATOR, 0, null());
    item(popup, ID_QUIT, "Quit", false);
    let mut point = POINT { x: 0, y: 0 };
    GetCursorPos(&mut point);
    SetForegroundWindow(window);
    let chosen = TrackPopupMenu(
        popup,
        TPM_RETURNCMD | TPM_RIGHTBUTTON,
        point.x,
        point.y,
        0,
        window,
        null(),
    ) as usize;
    DestroyMenu(popup);
    match chosen {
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
        ID_WINDOW => ui::show(window),
        ID_STARTUP => set_start_with_windows(!starts_with_windows()),
        ID_QUIT => {
            DestroyWindow(window);
            return;
        }
        v if v >= ID_VOLUME => {
            VOLUME.store((v - ID_VOLUME) as u32, Ordering::Relaxed);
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
    if !repeat && !MUTED.load(Ordering::Relaxed) {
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
        if !MUTED.load(Ordering::Relaxed) {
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
        // wparam: the settings window, which owns the drop-down.
        WM_CHOOSE | WM_CHOOSE_MOUSE => {
            let mouse = msg == WM_CHOOSE_MOUSE;
            let owner = if wparam == 0 { window } else { wparam as HWND };
            let current = if mouse {
                (*app).mouse_pack_path.clone()
            } else {
                (*app).pack_path.clone()
            };
            if let Some(path) = pick_pack(owner, current.as_ref()) {
                load_as(app, path, mouse);
                tray(window, &*app, NIM_MODIFY);
            }
            return 0;
        }
        WM_SHOW => {
            sync_ui(app);
            ui::show(window);
            return 0;
        }
        WM_TOGGLE_MUTE => {
            MUTED.fetch_xor(true, Ordering::Relaxed);
            sync_ui(app);
            tray(window, &*app, NIM_MODIFY);
            return 0;
        }
        WM_TOGGLE_STARTUP => {
            set_start_with_windows(!starts_with_windows());
            sync_ui(app);
            return 0;
        }
        WM_VOLUME => {
            VOLUME.store(wparam as u32, Ordering::Relaxed);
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
        }));
        SetWindowLongPtrW(window, GWLP_USERDATA, app as isize);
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
        tray(window, &*app, NIM_MODIFY);
        // A sign-in start stays in the tray once the remembered pack is
        // back; with nothing to play, open the window so a pack can be chosen.
        sync_ui(app);
        let nothing_loaded = (*app).pack_path.is_none() && (*app).mouse_pack_path.is_none();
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
