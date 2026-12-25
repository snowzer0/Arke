//! Resolve desktop icons on a COM worker. Only the desktop's list view is queried.

use crate::{explorer::Services, settings::SettingsStore};
use gpui::{App, Window};
use std::{path::PathBuf, time::Duration};
use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Dwm::{DWMWA_BORDER_COLOR, DwmSetWindowAttribute},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
    System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    },
    UI::{
        Accessibility::*,
        Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON},
        Shell::{FOLDERID_Desktop, FOLDERID_PublicDesktop},
        WindowsAndMessaging::*,
    },
};

pub(super) fn stage(window: &Window, target: gpui::Size<gpui::Pixels>) {
    let Some(raw) = crate::shell::window_ref(window) else {
        return;
    };
    let scale = window.scale_factor();
    unsafe {
        let no_border: u32 = 0xffff_fffe;
        let _ = DwmSetWindowAttribute(
            HWND(raw.raw() as _),
            DWMWA_BORDER_COLOR,
            std::ptr::addr_of!(no_border).cast(),
            std::mem::size_of_val(&no_border) as u32,
        );
        let right = GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let _ = SetWindowPos(
            HWND(raw.raw() as _),
            Some(HWND_TOPMOST),
            right + 32,
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            (f32::from(target.width) * scale).round() as i32,
            (f32::from(target.height) * scale).round() as i32,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

pub(super) fn place(window: &Window, (x, y): (i32, i32), target: gpui::Size<gpui::Pixels>) {
    let Some(raw) = crate::shell::window_ref(window) else {
        return;
    };
    let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return;
    }
    let work = info.rcWork;
    let scale = window.scale_factor();
    let w = ((f32::from(target.width) * scale).round() as i32)
        .clamp(1, (work.right - work.left).max(1));
    let h = ((f32::from(target.height) * scale).round() as i32)
        .clamp(1, (work.bottom - work.top).max(1));
    let left = if x + 20 + w <= work.right {
        x + 20
    } else {
        x - w - 20
    }
    .clamp(work.left, work.right - w);
    let top = (y - 16).clamp(work.top, work.bottom - h);
    let _ = unsafe {
        SetWindowPos(
            HWND(raw.raw() as _),
            Some(HWND_TOPMOST),
            left,
            top,
            w,
            h,
            SWP_NOACTIVATE,
        )
    };
}

fn class(hwnd: HWND) -> String {
    let mut name = [0u16; 64];
    // SAFETY: the slice is writable and the API bounds its write by the length.
    let len = unsafe { GetClassNameW(hwnd, &mut name) };
    String::from_utf16_lossy(&name[..len as usize])
}

fn desktop_point() -> Option<POINT> {
    // SAFETY: reads the current mouse button states.
    if unsafe { GetAsyncKeyState(VK_LBUTTON.0.into()) } < 0
        || unsafe { GetAsyncKeyState(VK_RBUTTON.0.into()) } < 0
    {
        return None;
    }
    let mut point = POINT::default();
    // SAFETY: point is writable.
    unsafe { GetCursorPos(&mut point) }.ok()?;
    // SAFETY: the point is in screen coordinates.
    let hwnd = unsafe { WindowFromPoint(point) };
    if class(hwnd) != "SysListView32" {
        return None;
    }
    // SAFETY: querying the root of the window under the pointer.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    matches!(class(root).as_str(), "Progman" | "WorkerW").then_some(point)
}

fn item(automation: &IUIAutomation, point: POINT) -> Option<(String, RECT)> {
    // SAFETY: all UI Automation objects are used on their creating COM thread.
    let mut item = unsafe { automation.ElementFromPoint(point) }.ok()?;
    // SAFETY: the control tree walker belongs to the same apartment.
    let walker = unsafe { automation.ControlViewWalker() }.ok()?;
    for _ in 0..3 {
        // SAFETY: the element is alive on this apartment.
        if unsafe { item.CurrentControlType() }.ok()? == UIA_ListItemControlTypeId {
            // SAFETY: the getter returns an owned string.
            let name = unsafe { item.CurrentName() }.ok()?.to_string();
            // SAFETY: the getter returns a screen rectangle by value.
            let bounds = unsafe { item.CurrentBoundingRectangle() }.ok()?;
            return Some((name, bounds));
        }
        // SAFETY: walker and element are in this apartment.
        item = unsafe { walker.GetParentElement(&item) }.ok()?;
    }
    None
}

fn resolve(name: &str) -> Option<PathBuf> {
    let mut matching = None;
    for id in [&FOLDERID_Desktop, &FOLDERID_PublicDesktop] {
        let Some(folder) = crate::platform::windows::known_folder(id) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .file_name()?
                .to_string_lossy()
                .eq_ignore_ascii_case(name)
            {
                return Some(path);
            }
            if path
                .file_stem()?
                .to_string_lossy()
                .eq_ignore_ascii_case(name)
            {
                if matching.is_some() {
                    return None;
                }
                matching = Some(path);
            }
        }
    }
    matching
}

fn watch(
    enabled: flume::Receiver<Option<Duration>>,
    output: flume::Sender<Option<(PathBuf, arke_core::Entry, (i32, i32))>>,
    fs: std::sync::Arc<dyn arke_core::Fs>,
) {
    // SAFETY: this worker initializes COM once and releases its objects before uninitializing.
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        return;
    }
    // SAFETY: the requested interface is the UI Automation client of the initialized apartment.
    let automation: windows::core::Result<IUIAutomation> =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) };
    if let Ok(automation) = automation {
        let mut delay = None;
        let mut pending = None;
        let mut last = None;
        let mut bounds: Option<RECT> = None;
        loop {
            let change = if delay.is_some() {
                enabled.recv_timeout(Duration::from_millis(32))
            } else {
                enabled
                    .recv()
                    .map_err(|_| flume::RecvTimeoutError::Disconnected)
            };
            match change {
                Ok(value) => {
                    delay = value;
                    pending = None;
                    last = None;
                }
                Err(flume::RecvTimeoutError::Disconnected) => break,
                Err(flume::RecvTimeoutError::Timeout) => {}
            }
            let point = delay.and_then(|_| desktop_point());
            if point == last && pending.is_none() && delay.is_some() {
                continue;
            }
            last = point;
            if let Some(p) = point
                && bounds.is_some_and(|r| {
                    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
                })
            {
                continue;
            }
            if bounds.take().is_some() && output.send(None).is_err() {
                break;
            }
            let Some(p) = point else {
                pending = None;
                continue;
            };
            let (origin, start) = pending.get_or_insert((p, std::time::Instant::now()));
            if (origin.x - p.x).abs() > 5 || (origin.y - p.y).abs() > 5 {
                *origin = p;
                *start = std::time::Instant::now();
            }
            if start.elapsed() < delay.unwrap_or_default() {
                continue;
            }
            pending = None;
            if let Some((name, rect)) = item(&automation, p) {
                bounds = Some(rect);
                if let Some(path) = resolve(&name)
                    && let Ok(entry) = fs.stat(&path)
                    && output
                        .send(Some((path, entry, (rect.right, rect.top))))
                        .is_err()
                {
                    break;
                }
            }
        }
    }
    // SAFETY: balances this worker's successful initialization.
    unsafe { CoUninitialize() };
}

pub(crate) fn start_desktop(services: Services, cx: &mut App) {
    let store = SettingsStore::global(cx);
    let (tx, enabled) = flume::unbounded();
    let (output, rx) = flume::unbounded();
    let setting = |s: &crate::settings::Settings| {
        s.auto_preview
            .then(|| Duration::from_millis(u64::from(s.hover_delay_ms.min(1000))))
    };
    let mut on = setting(&store.read(cx).settings);
    let _ = tx.send(on);
    cx.observe(&store, move |store, cx| {
        let value = setting(&store.read(cx).settings);
        if value != on {
            on = value;
            let _ = tx.send(on);
        }
    })
    .detach();
    let fs = services.fs.clone();
    crate::explorer::spawn_thread("desktop-hover", move || watch(enabled, output, fs));
    cx.spawn(async move |cx| {
        let mut showing = None;
        while let Ok(mut next) = rx.recv_async().await {
            for newer in rx.try_iter() {
                next = newer;
            }
            drop(showing.take());
            if let Some((path, entry, anchor)) = next {
                showing = cx.update(|cx| {
                    if !super::eligible(&path, &entry, cx) {
                        return None;
                    }
                    super::open(services.clone(), path, entry, anchor, None, cx)
                });
            }
        }
    })
    .detach();
}
