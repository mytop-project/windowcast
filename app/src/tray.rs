//! The tray icon that keeps the app at hand while its window is closed:
//! Open, Pause sharing and Quit. Linux shows it as a StatusNotifierItem
//! (KDE Plasma's tray; GNOME with its AppIndicator extension); Windows in
//! the notification area. Where there is no tray, [`Tray::start`] gives
//! `None` and closing the window quits the app.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;

/// What the tray, or another launch of the app, asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Show the window.
    Open,
    /// Pause sharing (true) or share again (false).
    Pause(bool),
    Quit,
}

/// Where tray events go: the window while it is open (woken to read them),
/// and the app's main loop while it is closed.
pub struct Events {
    sender: Mutex<Sender<Event>>,
    receiver: Mutex<Receiver<Event>>,
    window: Mutex<Option<eframe::egui::Context>>,
}

impl Events {
    pub fn new() -> Self {
        let (sender, receiver) = channel();
        Events {
            sender: Mutex::new(sender),
            receiver: Mutex::new(receiver),
            window: Mutex::new(None),
        }
    }

    pub fn send(&self, event: Event) {
        let _ = self.sender.lock().expect("events").send(event);
        if let Some(window) = &*self.window.lock().expect("window") {
            window.request_repaint();
        }
    }

    /// The window that reads events while it is open; `None` once closed.
    pub fn set_window(&self, window: Option<eframe::egui::Context>) {
        *self.window.lock().expect("window") = window;
    }

    pub fn try_next(&self) -> Option<Event> {
        self.receiver.lock().expect("events").try_recv().ok()
    }

    /// Waits for the next event (the window is closed).
    pub fn next(&self) -> Event {
        self.receiver
            .lock()
            .expect("events")
            .recv()
            .unwrap_or(Event::Quit)
    }
}

/// What the tray says about sharing: on, paused, or nothing to switch
/// (sharing is off for a reason the window explains, or handled elsewhere).
pub type Sharing = Option<bool>;

pub struct Tray {
    #[cfg(target_os = "linux")]
    inner: linux::Tray,
    #[cfg(windows)]
    inner: windows_tray::Tray,
}

impl Tray {
    #[cfg(target_os = "linux")]
    pub fn start(
        runtime: &tokio::runtime::Handle,
        events: std::sync::Arc<Events>,
        sharing: Sharing,
    ) -> Option<Tray> {
        linux::Tray::start(runtime, events, sharing).map(|inner| Tray { inner })
    }

    #[cfg(windows)]
    pub fn start(
        _runtime: &tokio::runtime::Handle,
        events: std::sync::Arc<Events>,
        sharing: Sharing,
    ) -> Option<Tray> {
        windows_tray::Tray::start(events, sharing).map(|inner| Tray { inner })
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    pub fn start(
        _runtime: &tokio::runtime::Handle,
        _events: std::sync::Arc<Events>,
        _sharing: Sharing,
    ) -> Option<Tray> {
        None
    }

    pub fn set_sharing(&self, sharing: Sharing) {
        #[cfg(any(target_os = "linux", windows))]
        self.inner.set_sharing(sharing);
        #[cfg(not(any(target_os = "linux", windows)))]
        let _ = sharing;
    }
}

fn tip(sharing: Sharing) -> &'static str {
    match sharing {
        Some(true) => "windowcast: sharing this computer",
        Some(false) => "windowcast: sharing paused",
        None => "windowcast",
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::sync::Arc;
    use std::time::Duration;

    use ksni::menu::{CheckmarkItem, StandardItem};
    use ksni::{MenuItem, TrayMethods};

    use super::{Event, Events, Sharing};

    struct Item {
        events: Arc<Events>,
        sharing: Sharing,
    }

    impl ksni::Tray for Item {
        fn id(&self) -> String {
            "windowcast".into()
        }

        fn title(&self) -> String {
            "windowcast".into()
        }

        // The icon the desktop entry uses.
        fn icon_name(&self) -> String {
            "video-display".into()
        }

        fn tool_tip(&self) -> ksni::ToolTip {
            ksni::ToolTip {
                title: super::tip(self.sharing).into(),
                ..Default::default()
            }
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            self.events.send(Event::Open);
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            let mut menu = vec![StandardItem {
                label: "Open windowcast".into(),
                activate: Box::new(|item: &mut Self| item.events.send(Event::Open)),
                ..Default::default()
            }
            .into()];
            if let Some(on) = self.sharing {
                menu.push(
                    CheckmarkItem {
                        label: "Pause sharing".into(),
                        checked: !on,
                        activate: Box::new(move |item: &mut Self| {
                            item.events.send(Event::Pause(on))
                        }),
                        ..Default::default()
                    }
                    .into(),
                );
            }
            menu.push(MenuItem::Separator);
            menu.push(
                StandardItem {
                    label: "Quit".into(),
                    activate: Box::new(|item: &mut Self| item.events.send(Event::Quit)),
                    ..Default::default()
                }
                .into(),
            );
            menu
        }
    }

    pub struct Tray {
        runtime: tokio::runtime::Handle,
        handle: ksni::Handle<Item>,
    }

    impl Tray {
        pub fn start(
            runtime: &tokio::runtime::Handle,
            events: Arc<Events>,
            sharing: Sharing,
        ) -> Option<Self> {
            std::env::var_os("DBUS_SESSION_BUS_ADDRESS")?;
            // Started with the session, the panel may not be up yet: a
            // few tries before deciding there is no tray.
            let handle = runtime.block_on(async {
                for attempt in 0..5 {
                    let item = Item {
                        events: Arc::clone(&events),
                        sharing,
                    };
                    match item.spawn().await {
                        Ok(handle) => return Some(handle),
                        Err(ksni::Error::Dbus(e)) => {
                            eprintln!("no tray: {e}");
                            return None;
                        }
                        Err(e) if attempt == 4 => {
                            eprintln!("no tray: {e}");
                            return None;
                        }
                        Err(_) => tokio::time::sleep(Duration::from_secs(2)).await,
                    }
                }
                None
            })?;
            Some(Tray {
                runtime: runtime.clone(),
                handle,
            })
        }

        pub fn set_sharing(&self, sharing: Sharing) {
            self.runtime
                .block_on(self.handle.update(|item| item.sharing = sharing));
        }
    }
}

#[cfg(windows)]
mod windows_tray {
    use std::sync::atomic::{AtomicI8, AtomicU32, Ordering};
    use std::sync::{Arc, OnceLock};

    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW, NOTIFY_ICON_MESSAGE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
        DispatchMessageW, GetCursorPos, GetMessageW, LoadIconW, PostMessageW, PostQuitMessage,
        RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, TrackPopupMenu,
        TranslateMessage, IDI_APPLICATION, MF_CHECKED, MF_SEPARATOR, MF_STRING, MSG, TPM_NONOTIFY,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE,
        WM_CONTEXTMENU, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
    };

    use super::{Event, Events, Sharing};

    /// The icon's messages to its window, and the app's to the icon.
    const CALLBACK: u32 = WM_APP + 1;
    const SHARING_CHANGED: u32 = WM_APP + 2;
    const OPEN: usize = 1;
    const PAUSE: usize = 2;
    const QUIT: usize = 3;

    /// One tray per process: its events, what it says about sharing (-1
    /// nothing, 0 paused, 1 on) and Explorer's "taskbar created" message.
    static EVENTS: OnceLock<Arc<Events>> = OnceLock::new();
    static SHARING: AtomicI8 = AtomicI8::new(-1);
    static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

    fn sharing() -> Sharing {
        match SHARING.load(Ordering::SeqCst) {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    fn store(sharing: Sharing) {
        SHARING.store(
            match sharing {
                Some(true) => 1,
                Some(false) => 0,
                None => -1,
            },
            Ordering::SeqCst,
        );
    }

    fn send(event: Event) {
        if let Some(events) = EVENTS.get() {
            events.send(event);
        }
    }

    pub struct Tray {
        /// The icon's hidden window, as a number (a handle is not `Send`).
        window: isize,
    }

    impl Tray {
        pub fn start(events: Arc<Events>, sharing: Sharing) -> Option<Self> {
            if EVENTS.set(events).is_err() {
                return None;
            }
            store(sharing);
            let (ready, window) = std::sync::mpsc::channel();
            std::thread::spawn(move || unsafe { run(ready) });
            window.recv().ok().flatten().map(|window| Tray { window })
        }

        pub fn set_sharing(&self, sharing: Sharing) {
            store(sharing);
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(self.window as _)),
                    SHARING_CHANGED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }

    impl Drop for Tray {
        fn drop(&mut self) {
            unsafe {
                let _ = PostMessageW(Some(HWND(self.window as _)), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// The icon's thread: a hidden window for its messages, and their loop.
    unsafe fn run(ready: std::sync::mpsc::Sender<Option<isize>>) {
        let Ok(instance) = GetModuleHandleW(None) else {
            let _ = ready.send(None);
            return;
        };
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance.into(),
            lpszClassName: w!("windowcast tray"),
            ..Default::default()
        };
        RegisterClassW(&class);
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::SeqCst,
        );
        let Ok(window) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("windowcast tray"),
            w!("windowcast"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        ) else {
            let _ = ready.send(None);
            return;
        };
        if !icon(window, NIM_ADD) {
            let _ = DestroyWindow(window);
            let _ = ready.send(None);
            return;
        }
        let _ = ready.send(Some(window.0 as isize));
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }

    /// Adds, updates or removes the icon.
    unsafe fn icon(window: HWND, what: NOTIFY_ICON_MESSAGE) -> bool {
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: CALLBACK,
            ..Default::default()
        };
        // The program's own icon when it has one, else Windows' plain one.
        let instance = GetModuleHandleW(None).ok();
        data.hIcon = instance
            .and_then(|instance| LoadIconW(Some(instance.into()), PCWSTR(1 as _)).ok())
            .or_else(|| LoadIconW(None, IDI_APPLICATION).ok())
            .unwrap_or_default();
        for (slot, unit) in data
            .szTip
            .iter_mut()
            .zip(super::tip(sharing()).encode_utf16())
        {
            *slot = unit;
        }
        Shell_NotifyIconW(what, &data).as_bool()
    }

    unsafe fn menu(window: HWND) {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let _ = AppendMenuW(menu, MF_STRING, OPEN, w!("Open windowcast"));
        if let Some(on) = sharing() {
            let checked = if on {
                MF_STRING
            } else {
                MF_STRING | MF_CHECKED
            };
            let _ = AppendMenuW(menu, checked, PAUSE, w!("Pause sharing"));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, QUIT, w!("Quit"));
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // So the menu closes when the person clicks elsewhere.
        let _ = SetForegroundWindow(window);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            at.x,
            at.y,
            None,
            window,
            None,
        );
        let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        match chosen.0 as usize {
            OPEN => send(Event::Open),
            PAUSE => send(Event::Pause(sharing() == Some(true))),
            QUIT => send(Event::Quit),
            _ => {}
        }
    }

    unsafe extern "system" fn procedure(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            CALLBACK => {
                match (lparam.0 & 0xffff) as u32 {
                    WM_LBUTTONUP => send(Event::Open),
                    WM_RBUTTONUP | WM_CONTEXTMENU => menu(window),
                    _ => {}
                }
                LRESULT(0)
            }
            SHARING_CHANGED => {
                icon(window, NIM_MODIFY);
                LRESULT(0)
            }
            WM_CLOSE => {
                icon(window, NIM_DELETE);
                let _ = DestroyWindow(window);
                PostQuitMessage(0);
                LRESULT(0)
            }
            // Explorer restarted: the icon has to be added again.
            _ if message != 0 && message == TASKBAR_CREATED.load(Ordering::SeqCst) => {
                icon(window, NIM_ADD);
                LRESULT(0)
            }
            _ => DefWindowProcW(window, message, wparam, lparam),
        }
    }
}
