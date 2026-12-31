//! Which of the windows ScreenCaptureKit reports a client may see, and how
//! each is described to it. Plain data so the rules are tested on every
//! system; `sck` fills a [`Candidate`] from each `SCWindow`.

use windowcast_protocol::{selection, WindowId, WindowInfo, WindowKind};

/// Windows smaller than this, in points, on either side are not offered:
/// status items, drag handles and the like that ScreenCaptureKit lists
/// at the normal window level.
pub const MIN_SIDE_POINTS: f64 = 40.0;

/// Programs whose windows at the normal level are parts of the desktop
/// rather than windows a person works in.
const SYSTEM_BUNDLES: &[&str] = &[
    "com.apple.dock",
    "com.apple.WindowManager",
    "com.apple.controlcenter",
    "com.apple.notificationcenterui",
    "com.apple.screencaptureui",
];

/// One window as ScreenCaptureKit describes it.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    /// Its CGWindowID.
    pub id: u32,
    /// `None` when the system withholds it (no Screen Recording
    /// permission) or the window has none.
    pub title: Option<String>,
    pub app_name: String,
    pub bundle_id: String,
    pub pid: i32,
    /// The window level; 0 is ordinary windows.
    pub layer: i64,
    pub on_screen: bool,
    /// Top-left corner and size in points, in global display space.
    pub frame: (f64, f64, f64, f64),
}

/// Whether a client is offered `window`. `own_pid` is this agent's, whose
/// windows (if it ever has any) are never offered.
pub fn listable(window: &Candidate, own_pid: i32) -> bool {
    let (_, _, width, height) = window.frame;
    window.layer == 0
        && window.on_screen
        && window.pid != own_pid
        && width >= MIN_SIDE_POINTS
        && height >= MIN_SIDE_POINTS
        && !SYSTEM_BUNDLES.contains(&window.bundle_id.as_str())
}

/// The window's id on the wire.
pub fn window_id(cg_window_id: u32) -> WindowId {
    WindowId(u64::from(cg_window_id))
}

/// The CGWindowID behind a wire id, when it can be one.
pub fn cg_window_id(window: WindowId) -> Option<u32> {
    u32::try_from(window.0).ok()
}

/// A size in points as pixels at `scale` pixels a point: even (encoders
/// need it) and at least 2 by 2.
pub fn pixel_size(width: f64, height: f64, scale: f64) -> (u32, u32) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let side = |points: f64| -> u32 {
        let pixels = (points.max(0.0) * scale).round().min(16_384.0) as u32;
        (pixels & !1).max(2)
    };
    (side(width), side(height))
}

/// How a client sees `window`, with `scale` pixels a point on its display.
pub fn info(window: &Candidate, scale: f64) -> WindowInfo {
    let (x, y, width, height) = window.frame;
    let (width, height) = pixel_size(width, height, scale);
    let title = match window.title.as_deref().map(str::trim) {
        Some(title) if !title.is_empty() => title.to_owned(),
        _ => window.app_name.clone(),
    };
    let app_id = if window.bundle_id.is_empty() {
        window.app_name.clone()
    } else {
        window.bundle_id.clone()
    };
    WindowInfo {
        id: window_id(window.id),
        content: selection::classify(&app_id, &title),
        title,
        app_id,
        width,
        height,
        focused: false,
        owner: None,
        kind: WindowKind::Normal,
        position: Some(((x * scale).round() as i32, (y * scale).round() as i32)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> Candidate {
        Candidate {
            id: 4242,
            title: Some("notes.txt".into()),
            app_name: "TextEdit".into(),
            bundle_id: "com.apple.TextEdit".into(),
            pid: 700,
            layer: 0,
            on_screen: true,
            frame: (100.0, 50.0, 640.5, 480.0),
        }
    }

    #[test]
    fn an_ordinary_window_is_offered() {
        assert!(listable(&editor(), 1));
    }

    #[test]
    fn menus_panels_and_the_desktop_are_not_offered() {
        let floating = Candidate {
            layer: 3,
            ..editor()
        };
        let hidden = Candidate {
            on_screen: false,
            ..editor()
        };
        let tiny = Candidate {
            frame: (0.0, 0.0, 22.0, 600.0),
            ..editor()
        };
        let dock = Candidate {
            bundle_id: "com.apple.dock".into(),
            ..editor()
        };
        for window in [floating, hidden, tiny, dock] {
            assert!(!listable(&window, 1), "{window:?}");
        }
    }

    #[test]
    fn the_agents_own_windows_are_never_offered() {
        assert!(!listable(&editor(), 700));
    }

    #[test]
    fn sizes_are_even_pixels_at_the_displays_scale() {
        assert_eq!(pixel_size(640.5, 480.0, 2.0), (1280, 960));
        assert_eq!(pixel_size(641.0, 481.0, 1.0), (640, 480));
        assert_eq!(pixel_size(0.5, -3.0, 1.0), (2, 2));
        assert_eq!(pixel_size(100.0, 100.0, f64::NAN), (100, 100));
        assert_eq!(pixel_size(1e9, 10.0, 2.0), (16_384, 20));
    }

    #[test]
    fn a_window_is_described_by_its_title_bundle_and_pixels() {
        let info = info(&editor(), 2.0);
        assert_eq!(info.id, WindowId(4242));
        assert_eq!(info.title, "notes.txt");
        assert_eq!(info.app_id, "com.apple.TextEdit");
        assert_eq!((info.width, info.height), (1280, 960));
        assert_eq!(info.position, Some((200, 100)));
        assert_eq!(info.kind, WindowKind::Normal);
        assert_eq!(info.owner, None);
    }

    #[test]
    fn a_withheld_title_falls_back_to_the_program_name() {
        let untitled = Candidate {
            title: None,
            ..editor()
        };
        assert_eq!(info(&untitled, 1.0).title, "TextEdit");
        let blank = Candidate {
            title: Some("  ".into()),
            bundle_id: String::new(),
            ..editor()
        };
        let described = info(&blank, 1.0);
        assert_eq!(described.title, "TextEdit");
        assert_eq!(described.app_id, "TextEdit");
    }

    #[test]
    fn ids_round_trip_and_reject_what_cannot_be_a_window_number() {
        assert_eq!(cg_window_id(window_id(77)), Some(77));
        assert_eq!(cg_window_id(WindowId(u64::from(u32::MAX) + 1)), None);
    }
}
