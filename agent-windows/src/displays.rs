//! The PC's displays, for whole-desktop mode: each is listed beside the
//! windows as [`WindowId::display`] and streamed as a whole.

use windowcast_protocol::{ContentHint, WindowId, WindowInfo, WindowKind};
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows_core::BOOL;

/// One display: its handle, its rectangle on the virtual desktop in
/// physical pixels, its device name (\\.\DISPLAY1), and whether it is the
/// primary.
#[derive(Clone)]
pub struct Display {
    pub monitor: HMONITOR,
    pub rect: RECT,
    pub name: String,
    pub primary: bool,
}

/// The displays, the primary first, then in Windows' order.
pub fn list() -> Vec<Display> {
    unsafe extern "system" fn each(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let found = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        found.push(monitor);
        BOOL(1)
    }
    let mut monitors: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(each),
            LPARAM(&mut monitors as *mut Vec<HMONITOR> as isize),
        );
    }
    let mut displays: Vec<Display> = monitors
        .into_iter()
        .filter_map(|monitor| {
            let mut info = MONITORINFOEXW {
                monitorInfo: MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
                    ..Default::default()
                },
                ..Default::default()
            };
            unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) }
                .as_bool()
                .then(|| {
                    let end = info.szDevice.iter().position(|&c| c == 0).unwrap_or(32);
                    Display {
                        monitor,
                        rect: info.monitorInfo.rcMonitor,
                        name: String::from_utf16_lossy(&info.szDevice[..end])
                            .trim_start_matches(r"\\.\")
                            .to_owned(),
                        // MONITORINFOF_PRIMARY
                        primary: info.monitorInfo.dwFlags & 1 != 0,
                    }
                })
        })
        .collect();
    displays.sort_by_key(|d| !d.primary);
    displays
}

/// Display `index` of [`list`], when there is one.
pub fn get(index: u8) -> Option<Display> {
    list().into_iter().nth(usize::from(index))
}

/// The displays as whole-desktop entries.
pub fn entries() -> Vec<WindowInfo> {
    let displays = list();
    let several = displays.len() > 1;
    displays
        .into_iter()
        .enumerate()
        .map(|(index, d)| WindowInfo {
            id: WindowId::display(index as u8),
            title: if several {
                format!(
                    "Display {}{}",
                    index + 1,
                    if d.primary { " (main)" } else { "" }
                )
            } else {
                "Whole desktop".into()
            },
            app_id: "display".into(),
            width: (d.rect.right - d.rect.left).max(0) as u32,
            height: (d.rect.bottom - d.rect.top).max(0) as u32,
            focused: false,
            content: ContentHint::General,
            owner: None,
            kind: WindowKind::Display,
            position: Some((d.rect.left, d.rect.top)),
        })
        .collect()
}
