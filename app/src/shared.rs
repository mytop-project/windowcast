//! What the window, the tray and the app's main loop share: whether this
//! computer is shared, the client that connects out, and the switches
//! for both.

use std::sync::Arc;

use crate::client::ClientRole;
use crate::config::Store;
use crate::host::HostRole;
use crate::tray::{Events, Tray};

/// How this computer is shared.
pub enum Sharing {
    /// By this app: on or paused.
    Host(Arc<HostRole>),
    /// By the windowcast agent service already running on this computer:
    /// the app does not start a second host beside it.
    Service,
    /// Not at all, and why (no desktop session to capture, a compositor
    /// that refused).
    Unavailable(String),
}

pub struct Shared {
    pub store: Arc<Store>,
    pub sharing: Sharing,
    pub client: Option<Result<Arc<ClientRole>, String>>,
    pub events: Arc<Events>,
    pub tray: std::sync::Mutex<Option<Tray>>,
    /// Whether this app keeps the start-with-the-computer entry: not when
    /// it runs on a data folder of its own (`--data-dir`).
    pub manages_autostart: bool,
}

impl Shared {
    pub fn host(&self) -> Option<&Arc<HostRole>> {
        match &self.sharing {
            Sharing::Host(host) => Some(host),
            _ => None,
        }
    }

    /// Shares this computer or pauses sharing, and remembers the choice.
    pub fn set_sharing(&self, on: bool) -> Result<(), String> {
        let Some(host) = self.host() else {
            return Err("this app is not sharing this computer".into());
        };
        let result = host.set_sharing(on);
        self.store.update(|config| config.sharing = on);
        self.update_tray();
        result
    }

    /// What the tray says about sharing.
    pub fn tray_sharing(&self) -> crate::tray::Sharing {
        self.host().and_then(|host| host.sharing().ok())
    }

    pub fn update_tray(&self) {
        if let Some(tray) = &*self.tray.lock().expect("tray") {
            tray.set_sharing(self.tray_sharing());
        }
    }

    pub fn has_tray(&self) -> bool {
        self.tray.lock().expect("tray").is_some()
    }

    /// Takes the tray icon down (the app is ending).
    pub fn close_tray(&self) {
        self.tray.lock().expect("tray").take();
    }

    pub fn set_start_at_login(&self, on: bool) -> Result<(), String> {
        if !self.manages_autostart {
            return Err(
                "this app runs on its own data folder, so it does not start with the computer"
                    .into(),
            );
        }
        crate::autostart::set(on)?;
        self.store.update(|config| config.start_at_login = on);
        Ok(())
    }
}

/// Whether the windowcast agent service (windowcast-agent-linux) runs on
/// this computer for this user.
#[cfg(target_os = "linux")]
pub fn agent_service_running() -> bool {
    let Ok(processes) = std::fs::read_dir("/proc") else {
        return false;
    };
    processes.flatten().any(|process| {
        std::fs::read_link(process.path().join("exe"))
            .ok()
            .and_then(|exe| exe.file_name().map(|name| name == "windowcast-agent-linux"))
            .unwrap_or(false)
    })
}

#[cfg(not(target_os = "linux"))]
pub fn agent_service_running() -> bool {
    false
}
