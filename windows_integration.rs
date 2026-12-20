//! The GPUI thread owns the clock HWND. Tray callbacks only enqueue commands.
use crate::{DEFAULT_HEIGHT, DEFAULT_WIDTH, MIN_HEIGHT, MIN_WIDTH};
use std::{
    cell::Cell,
    mem::size_of,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering},
        OnceLock,
    },
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{
        CreateBitmap, CreateDIBSection, DeleteObject, GetMonitorInfoW, MonitorFromWindow,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, MONITORINFO,
        MONITOR_DEFAULTTONEAREST,
    },
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, GetDoubleClickTime, GetKeyState, RegisterHotKey, UnregisterHotKey,
            MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, VK_LBUTTON, VK_SHIFT,
        },
        Shell::{
            DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass, Shell_NotifyIconW, NIF_ICON,
            NIF_MESSAGE, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
        },
        WindowsAndMessaging::*,
    },
};

const TRAY_CALLBACK: u32 = WM_APP + 1;
const HOTKEY_ID: i32 = 1;
const MENU_SHOW: usize = 1001;
const MENU_HIDE: usize = 1002;
const MENU_START: usize = 1003;
const MENU_PAUSE: usize = 1004;
const MENU_RESET: usize = 1005;
const MENU_INVERT: usize = 1006;
const MENU_HOTKEY: usize = 1007;
const MENU_DEFAULTS: usize = 1008;
const MENU_EXIT: usize = 1009;
const MENU_TIMER_STATUS: usize = 1010;
const TRAY_REFRESH: u32 = WM_APP + 2;
static TIMER_STATE: AtomicU32 = AtomicU32::new(0);
static MAIN_VISIBLE: AtomicBool = AtomicBool::new(false);
static INVERTED: AtomicBool = AtomicBool::new(false);
static HOTKEY_ENABLED: AtomicBool = AtomicBool::new(false);
static MAIN_WINDOW: AtomicIsize = AtomicIsize::new(0);
static TRAY_WINDOW: AtomicIsize = AtomicIsize::new(0);
static TRAY_ICON: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static COMMANDS: OnceLock<async_channel::Sender<UiCommand>> = OnceLock::new();
thread_local! { static START_SIZE:Cell<(i32,i32)>=const {Cell::new((0,0))}; }

#[derive(Clone, Copy)]
pub struct DragAnchor {
    x: i32,
    y: i32,
}

// GPUI already captures the pointer on left down. Manual positioning avoids Aero Snap.
pub fn begin_drag(raw: isize) -> Option<DragAnchor> {
    let mut rect = RECT::default();
    let mut p = POINT::default();
    unsafe {
        if GetWindowRect(raw as HWND, &mut rect) == 0 || GetCursorPos(&mut p) == 0 {
            return None;
        }
    }
    Some(DragAnchor {
        x: rect.left - p.x,
        y: rect.top - p.y,
    })
}
pub fn move_window(raw: isize, anchor: DragAnchor) {
    let mut p = POINT::default();
    unsafe {
        if GetAsyncKeyState(VK_LBUTTON.into()) < 0 && GetCursorPos(&mut p) != 0 {
            SetWindowPos(
                raw as HWND,
                HWND_TOPMOST,
                anchor.x + p.x,
                anchor.y + p.y,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

// Small status markers are redrawn only when the timer, visibility, or theme changes.
pub fn visible(raw: isize) -> bool {
    unsafe { IsWindowVisible(raw as HWND) != 0 }
}
pub fn set_main_visible(raw: isize, show: bool) {
    MAIN_VISIBLE.store(show, Ordering::Release);
    refresh_tray();
    unsafe {
        SetWindowPos(
            raw as HWND,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOSIZE
                | SWP_NOMOVE
                | SWP_NOACTIVATE
                | if show { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW },
        );
    }
}
fn scaled(hwnd: HWND, logical: i32) -> i32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    (logical * if dpi == 0 { 96 } else { dpi as i32 } + 48) / 96
}

pub fn reset_window(raw: isize) {
    let hwnd = raw as HWND;
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return;
        }
        let area = info.rcWork;
        let (w, h) = (scaled(hwnd, DEFAULT_WIDTH), scaled(hwnd, DEFAULT_HEIGHT));
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            area.left + (area.right - area.left - w) / 2,
            area.top + (area.bottom - area.top - h) / 2,
            w,
            h,
            SWP_NOACTIVATE,
        );
    }
}

pub fn prepare_main_window(raw: isize) {
    let hwnd = raw as HWND;
    MAIN_WINDOW.store(raw, Ordering::Release);
    unsafe {
        let icon = app_icon();
        if !icon.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, icon as LPARAM);
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, icon as LPARAM);
        }
        // Install before changing frame style so WM_NCCALCSIZE keeps the entire surface drawable.
        if SetWindowSubclass(hwnd, Some(clock_proc), 1, 0) == 0 {
            return;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        SetWindowLongW(
            hwnd,
            GWL_STYLE,
            ((style & !(WS_CAPTION | WS_MAXIMIZEBOX | WS_MINIMIZEBOX)) | WS_POPUP | WS_THICKFRAME)
                as i32,
        );
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
    reset_window(raw);
}

fn hit_test(x: i32, y: i32, w: i32, h: i32, edge: i32, grip: i32) -> u32 {
    if x >= w - grip && y >= h - grip {
        return HTBOTTOMRIGHT;
    }
    match (x < edge, x >= w - edge, y < edge, y >= h - edge) {
        (true, _, true, _) => HTTOPLEFT,
        (_, true, true, _) => HTTOPRIGHT,
        (true, _, _, true) => HTBOTTOMLEFT,
        (true, _, _, _) => HTLEFT,
        (_, true, _, _) => HTRIGHT,
        (_, _, true, _) => HTTOP,
        (_, _, _, true) => HTBOTTOM,
        _ => HTCLIENT,
    }
}

fn constrain(rect: &mut RECT, edge: u32, initial: (i32, i32), min: (i32, i32)) {
    let (w, h) = initial;
    if w <= 0 || h <= 0 {
        return;
    }
    let x = f64::from(rect.right - rect.left) / f64::from(w);
    let y = f64::from(rect.bottom - rect.top) / f64::from(h);
    // Drive a side drag by that side alone. For corners use the largest relative movement.
    let scale = match edge {
        WMSZ_LEFT | WMSZ_RIGHT => x,
        WMSZ_TOP | WMSZ_BOTTOM => y,
        _ if (x - 1.).abs() > (y - 1.).abs() => x,
        _ => y,
    }
    .max(f64::from(min.0) / f64::from(w))
    .max(f64::from(min.1) / f64::from(h));
    let nw = (f64::from(w) * scale).round() as i32;
    let nh = (f64::from(h) * scale).round() as i32;
    match edge {
        WMSZ_LEFT | WMSZ_TOPLEFT | WMSZ_BOTTOMLEFT => rect.left = rect.right - nw,
        WMSZ_TOP | WMSZ_BOTTOM => {
            rect.left += (rect.right - rect.left - nw) / 2;
            rect.right = rect.left + nw;
        }
        _ => rect.right = rect.left + nw,
    }
    match edge {
        WMSZ_TOP | WMSZ_TOPLEFT | WMSZ_TOPRIGHT => rect.top = rect.bottom - nh,
        WMSZ_LEFT | WMSZ_RIGHT => {
            rect.top += (rect.bottom - rect.top - nh) / 2;
            rect.bottom = rect.top + nh;
        }
        _ => rect.bottom = rect.top + nh,
    }
}

// GPUI's class does not request CS_DBLCLKS. Track just the resize corner without changing
// the class for every other window or swallowing double presses on the controls.
thread_local! { static LAST_GRIP:Cell<Option<(u32,i32,i32)>>=const{Cell::new(None)}; }
unsafe extern "system" fn clock_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match msg {
        WM_NCCALCSIZE => return 0,
        WM_ERASEBKGND => return 1,
        WM_NCHITTEST => {
            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r) != 0 {
                let x = lp as i16 as i32 - r.left;
                let y = (lp >> 16) as i16 as i32 - r.top;
                return hit_test(
                    x,
                    y,
                    r.right - r.left,
                    r.bottom - r.top,
                    scaled(hwnd, 4),
                    scaled(hwnd, 24),
                ) as LRESULT;
            }
        }
        WM_GETMINMAXINFO if lp != 0 => {
            // Windows supplies a writable MINMAXINFO for the duration of this message.
            let info = &mut *(lp as *mut MINMAXINFO);
            info.ptMinTrackSize = POINT {
                x: scaled(hwnd, MIN_WIDTH),
                y: scaled(hwnd, MIN_HEIGHT),
            };
            return 0;
        }
        WM_ENTERSIZEMOVE => {
            let mut r = RECT::default();
            START_SIZE.set(if GetWindowRect(hwnd, &mut r) != 0 {
                (r.right - r.left, r.bottom - r.top)
            } else {
                (0, 0)
            });
        }
        WM_SIZING if lp != 0 && GetKeyState(VK_SHIFT.into()) < 0 => {
            // WM_SIZING provides the proposed rectangle, valid until the handler returns.
            constrain(
                &mut *(lp as *mut RECT),
                wp as u32,
                START_SIZE.get(),
                (scaled(hwnd, MIN_WIDTH), scaled(hwnd, MIN_HEIGHT)),
            );
            return 1;
        }
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if wp as u32 == HTBOTTOMRIGHT => {
            let now = GetMessageTime() as u32;
            let x = lp as i16 as i32;
            let y = (lp >> 16) as i16 as i32;
            let double = LAST_GRIP
                .replace(Some((now, x, y)))
                .is_some_and(|(at, px, py)| {
                    now.wrapping_sub(at) <= GetDoubleClickTime()
                        && (x - px).abs() <= GetSystemMetrics(SM_CXDOUBLECLK) / 2
                        && (y - py).abs() <= GetSystemMetrics(SM_CYDOUBLECLK) / 2
                });
            if double && GetKeyState(VK_SHIFT.into()) < 0 {
                LAST_GRIP.set(None);
                let mut r = RECT::default();
                if GetWindowRect(hwnd, &mut r) != 0 {
                    let h = r.bottom - r.top;
                    let w = ((h * DEFAULT_WIDTH + DEFAULT_HEIGHT / 2) / DEFAULT_HEIGHT)
                        .max(scaled(hwnd, MIN_WIDTH));
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        0,
                        0,
                        w,
                        h,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                return 0;
            }
        }
        WM_NCDESTROY => {
            RemoveWindowSubclass(hwnd, Some(clock_proc), id);
            shutdown();
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

#[derive(Clone, Copy)]
pub enum UiCommand {
    Show,
    Hide,
    Start,
    Pause,
    Reset,
    Invert,
    ResetDefaults,
    Exit,
}
pub fn set_inverted(value: bool) {
    INVERTED.store(value, Ordering::Release);
    refresh_tray();
}
pub fn set_timer_state(state: TimerState) {
    TIMER_STATE.store(state as u32, Ordering::Release);
    refresh_tray();
}
#[repr(u32)]
#[derive(Clone, Copy)]
pub enum TimerState {
    Reset,
    Running,
    Paused,
}
fn refresh_tray() {
    let hwnd = TRAY_WINDOW.load(Ordering::Acquire) as HWND;
    if !hwnd.is_null() {
        unsafe { PostMessageW(hwnd, TRAY_REFRESH, 0, 0) };
    }
}
pub fn start() -> async_channel::Receiver<UiCommand> {
    let (tx, rx) = async_channel::unbounded();
    let _ = COMMANDS.set(tx);
    if let Err(e) = thread::Builder::new()
        .name("ppt-clock-tray".into())
        .spawn(tray_loop)
    {
        eprintln!("Tray startup: {e}");
    }
    rx
}
pub fn shutdown() {
    let hwnd = TRAY_WINDOW.load(Ordering::Acquire) as HWND;
    if !hwnd.is_null() {
        unsafe {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
    }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn tray_loop() {
    unsafe {
        let name = wide("PPTClockTrayWindow");
        let instance = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(tray_proc),
            hInstance: instance,
            lpszClassName: name.as_ptr(),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return;
        }
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
            Ordering::Release,
        );
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            name.as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            return;
        }
        TRAY_WINDOW.store(hwnd as isize, Ordering::Release);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        TRAY_WINDOW.store(0, Ordering::Release);
    }
}
static APP_ICON: OnceLock<isize> = OnceLock::new();

#[allow(clippy::manual_dangling_ptr)] // Win32 encodes integer resource IDs as pointer values.
fn app_icon() -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    let icon = *APP_ICON.get_or_init(|| unsafe {
        let instance = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null());
        LoadImageW(
            instance,
            1usize as *const u16,
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE,
        ) as isize
    });
    icon as _
}

unsafe fn tray_icon(hwnd: HWND, operation: u32) -> bool {
    let icon = if operation == NIM_DELETE {
        TRAY_ICON.load(Ordering::Acquire) as _
    } else {
        make_tray_icon()
    };
    if icon.is_null() {
        return false;
    }
    let data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON,
        uCallbackMessage: TRAY_CALLBACK,
        hIcon: icon,
        ..Default::default()
    };
    let success = Shell_NotifyIconW(operation, &data) != 0;
    if operation == NIM_DELETE {
        let old: windows_sys::Win32::UI::WindowsAndMessaging::HICON =
            TRAY_ICON.swap(0, Ordering::AcqRel) as _;
        if !old.is_null() {
            DestroyIcon(old);
        }
    } else if success {
        let old: windows_sys::Win32::UI::WindowsAndMessaging::HICON =
            TRAY_ICON.swap(icon as isize, Ordering::AcqRel) as _;
        if !old.is_null() {
            DestroyIcon(old);
        }
    } else {
        DestroyIcon(icon);
    }
    success
}

fn make_tray_icon() -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    use windows_sys::Win32::Graphics::Gdi::HBITMAP;

    const SIDE: i32 = 32;
    let mut pixels = vec![0u8; (SIDE * SIDE * 4) as usize];
    let mut set = |x: i32, y: i32, color: (u8, u8, u8)| {
        if (0..SIDE).contains(&x) && (0..SIDE).contains(&y) {
            let i = ((y * SIDE + x) * 4) as usize;
            pixels[i..i + 4].copy_from_slice(&[color.2, color.1, color.0, 255]);
        }
    };
    let circle = |pixels: &mut [u8], cx: f32, cy: f32, radius: f32, color: (u8, u8, u8)| {
        for y in 0..SIDE {
            for x in 0..SIDE {
                if (x as f32 - cx).powi(2) + (y as f32 - cy).powi(2) <= radius.powi(2) {
                    let i = ((y * SIDE + x) * 4) as usize;
                    pixels[i..i + 4].copy_from_slice(&[color.2, color.1, color.0, 255]);
                }
            }
        }
    };
    let line =
        |pixels: &mut [u8], from: (f32, f32), to: (f32, f32), width: f32, color: (u8, u8, u8)| {
            let (dx, dy) = (to.0 - from.0, to.1 - from.1);
            let length = dx * dx + dy * dy;
            for y in 0..SIDE {
                for x in 0..SIDE {
                    let t = ((x as f32 - from.0) * dx + (y as f32 - from.1) * dy) / length;
                    let t = t.clamp(0., 1.);
                    let (px, py) = (from.0 + t * dx, from.1 + t * dy);
                    if (x as f32 - px).powi(2) + (y as f32 - py).powi(2) <= width * width / 4. {
                        let i = ((y * SIDE + x) * 4) as usize;
                        pixels[i..i + 4].copy_from_slice(&[color.2, color.1, color.0, 255]);
                    }
                }
            }
        };

    let inverted = INVERTED.load(Ordering::Acquire);
    let (tile, face) = ((27, 40, 58), (245, 245, 245));
    for y in 0..SIDE {
        for x in 0..SIDE {
            let qx = (x as f32).clamp(7., 24.) - x as f32;
            let qy = (y as f32).clamp(7., 24.) - y as f32;
            if qx * qx + qy * qy <= 6. * 6. {
                set(x, y, tile);
            }
        }
    }
    circle(&mut pixels, 15.5, 15.5, 10.5, face);
    let hand = (27, 40, 58);
    line(&mut pixels, (15.5, 15.5), (15.5, 9.), 2.4, hand);
    line(&mut pixels, (15.5, 15.5), (21., 17.), 2., (239, 120, 58));
    circle(&mut pixels, 15.5, 15.5, 1.5, (239, 120, 58));

    if inverted {
        for [blue, green, red, alpha] in pixels.as_chunks_mut::<4>().0.iter_mut() {
            if *alpha != 0 {
                *blue = 255 - *blue;
                *green = 255 - *green;
                *red = 255 - *red;
            }
        }
    }
    let timer_color = match TIMER_STATE.load(Ordering::Acquire) {
        1 => (46, 190, 92),
        2 => (245, 183, 55),
        _ => (145, 151, 160),
    };
    let visibility_color = if MAIN_VISIBLE.load(Ordering::Acquire) {
        (46, 190, 92)
    } else {
        (145, 151, 160)
    };
    let outline = if inverted {
        (27, 40, 58)
    } else {
        (245, 245, 245)
    };
    circle(&mut pixels, 25., 6.8, 6., outline);
    circle(&mut pixels, 25., 6.8, 4.5, timer_color);
    circle(&mut pixels, 25., 25.2, 6., outline);
    circle(&mut pixels, 25., 25.2, 4.5, visibility_color);

    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIDE,
            biHeight: -SIDE,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = null_mut();
    unsafe {
        let color = CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if color.is_null() || bits.is_null() {
            return null_mut();
        }
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast(), pixels.len());
        let mask: HBITMAP = CreateBitmap(SIDE, SIDE, 1, 1, null());
        if mask.is_null() {
            DeleteObject(color);
            return null_mut();
        }
        let icon = CreateIconIndirect(&ICONINFO {
            fIcon: 1,
            hbmMask: mask,
            hbmColor: color,
            ..Default::default()
        });
        DeleteObject(mask);
        DeleteObject(color);
        icon
    }
}
unsafe fn register_key(hwnd: HWND) {
    let ok = RegisterHotKey(
        hwnd,
        HOTKEY_ID,
        MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
        u32::from(b'P'),
    ) != 0;
    HOTKEY_ENABLED.store(ok, Ordering::Release);
}
unsafe fn menu(hwnd: HWND) {
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    let visible = MAIN_VISIBLE.load(Ordering::Acquire);
    let state = TIMER_STATE.load(Ordering::Acquire);
    let inverted = INVERTED.load(Ordering::Acquire);
    let enabled = HOTKEY_ENABLED.load(Ordering::Acquire);
    let add = |id, label: &str, flags| {
        AppendMenuW(menu, MF_STRING | flags, id, wide(label).as_ptr());
    };
    add(
        MENU_SHOW,
        "Show",
        if visible { MF_CHECKED } else { MF_UNCHECKED },
    );
    add(
        MENU_HIDE,
        "Hide",
        if visible { MF_UNCHECKED } else { MF_CHECKED },
    );
    add(
        MENU_HOTKEY,
        "Ctrl+Shift+P",
        if enabled { MF_CHECKED } else { MF_UNCHECKED },
    );
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    add(MENU_START, "Start", MF_UNCHECKED);
    add(MENU_PAUSE, "Pause", MF_UNCHECKED);
    add(MENU_RESET, "Reset", MF_UNCHECKED);
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    let timer_label = match state {
        1 => "Timer: Running",
        2 => "Timer: Paused",
        _ => "Timer: Reset",
    };
    add(MENU_TIMER_STATUS, timer_label, MF_CHECKED | MF_GRAYED);
    add(
        MENU_INVERT,
        "Invert colors",
        if inverted { MF_CHECKED } else { MF_UNCHECKED },
    );
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    add(MENU_DEFAULTS, "Restore defaults", MF_UNCHECKED);
    add(MENU_EXIT, "Exit", MF_UNCHECKED);
    let mut p = POINT::default();
    GetCursorPos(&mut p);
    SetForegroundWindow(hwnd);
    TrackPopupMenu(
        menu,
        TPM_LEFTALIGN | TPM_BOTTOMALIGN,
        p.x,
        p.y,
        0,
        hwnd,
        null(),
    );
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);
}
fn send(command: UiCommand) {
    if let Some(tx) = COMMANDS.get() {
        let _ = tx.try_send(command);
    }
}
unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            register_key(hwnd);
        }
        WM_HOTKEY if wp == HOTKEY_ID as usize && HOTKEY_ENABLED.load(Ordering::Acquire) => {
            set_main_visible(
                MAIN_WINDOW.load(Ordering::Acquire),
                !MAIN_VISIBLE.load(Ordering::Acquire),
            )
        }
        TRAY_CALLBACK if lp as u32 == WM_RBUTTONUP => menu(hwnd),
        TRAY_CALLBACK if lp as u32 == WM_LBUTTONDBLCLK => {
            set_main_visible(MAIN_WINDOW.load(Ordering::Acquire), true);
        }
        TRAY_REFRESH => {
            tray_icon(hwnd, NIM_MODIFY);
        }
        WM_COMMAND => match wp & 0xffff {
            MENU_SHOW => send(UiCommand::Show),
            MENU_HIDE => send(UiCommand::Hide),
            MENU_START => send(UiCommand::Start),
            MENU_PAUSE => send(UiCommand::Pause),
            MENU_RESET => send(UiCommand::Reset),
            MENU_INVERT => send(UiCommand::Invert),
            MENU_DEFAULTS => send(UiCommand::ResetDefaults),
            MENU_EXIT => send(UiCommand::Exit),
            MENU_TIMER_STATUS => {}
            MENU_HOTKEY => {
                if HOTKEY_ENABLED.load(Ordering::Acquire) {
                    if UnregisterHotKey(hwnd, HOTKEY_ID) != 0 {
                        HOTKEY_ENABLED.store(false, Ordering::Release);
                    }
                } else {
                    register_key(hwnd);
                    if !HOTKEY_ENABLED.load(Ordering::Acquire) {
                        MessageBoxW(
                            hwnd,
                            wide("Ctrl+Shift+P 无法注册，请检查是否已被占用。").as_ptr(),
                            wide("PPT Clock").as_ptr(),
                            MB_ICONWARNING,
                        );
                    }
                }
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        },
        WM_DESTROY => {
            KillTimer(hwnd, 1);
            UnregisterHotKey(hwnd, HOTKEY_ID);
            tray_icon(hwnd, NIM_DELETE);
            PostQuitMessage(0);
        }
        WM_TIMER if wp == 1 => {}
        _ if msg != 0 && msg == TASKBAR_CREATED.load(Ordering::Acquire) => {}
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    if msg == WM_CREATE
        || msg == WM_TIMER
        || (msg != 0 && msg == TASKBAR_CREATED.load(Ordering::Acquire))
    {
        if tray_icon(hwnd, NIM_ADD) {
            KillTimer(hwnd, 1);
        } else {
            SetTimer(hwnd, 1, Duration::from_secs(3).as_millis() as u32, None);
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proportional_side_drag_can_shrink() {
        let mut r = RECT {
            left: 0,
            top: 0,
            right: 280,
            bottom: 220,
        };
        constrain(&mut r, WMSZ_RIGHT, (560, 220), (210, 80));
        assert_eq!((r.right, r.top, r.bottom), (280, 55, 165));
    }
    #[test]
    fn corner_drag_respects_minimum_and_anchor() {
        let mut r = RECT {
            left: 50,
            top: 20,
            right: 80,
            bottom: 32,
        };
        constrain(&mut r, WMSZ_BOTTOMRIGHT, (280, 110), (210, 80));
        assert_eq!((r.left, r.top, r.right, r.bottom), (50, 20, 260, 103));
    }
    #[test]
    fn controls_do_not_start_resizes() {
        assert_eq!(hit_test(176, 60, 210, 80, 4, 24), HTCLIENT);
        assert_eq!(hit_test(192, 16, 210, 80, 4, 24), HTCLIENT);
        assert_eq!(hit_test(196, 66, 210, 80, 4, 24), HTBOTTOMRIGHT);
    }
}
