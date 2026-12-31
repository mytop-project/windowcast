//! The app's configuration: whether this computer shares itself, how the
//! app starts, and the settings for sharing and for connecting out, kept
//! as JSON in the data folder and saved whenever the UI changes them.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use windowcast_protocol::selection::BackendRule;
use windowcast_protocol::StreamLimits;

/// The roles older versions chose between. Read from old configuration
/// files and the old `--role` option only, to carry the choice over:
/// "client" meant this computer did not share itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Roles {
    Host,
    Client,
    Both,
}

impl Roles {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "host" => Some(Self::Host),
            "client" => Some(Self::Client),
            "both" => Some(Self::Both),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// This computer is shared: paired devices can connect to it. Paused
    /// when off, with the app still able to connect out.
    pub sharing: bool,
    /// The app starts with the computer, out of sight in the tray.
    pub start_at_login: bool,
    /// An older configuration's roles, read once and not written back.
    #[serde(rename = "roles", skip_serializing)]
    pub legacy_roles: Option<Roles>,
    pub host: HostSettings,
    pub client: ClientSettings,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            sharing: true,
            start_at_login: true,
            legacy_roles: None,
            host: HostSettings::default(),
            client: ClientSettings::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostSettings {
    /// Signaling address, `ADDR:PORT`.
    pub listen: String,
    /// Whether a PIN is shown at start for a new client to pair.
    pub pairing: bool,
    /// The agent's encoder option (`auto`, `nvenc`, `quicksync`, ...).
    pub encoder: String,
    /// Linux: which FFmpeg the GPU encoders come from: `auto` (the
    /// system's, then the one bundled with windowcast), `system`,
    /// `bundled`, or a folder holding libavcodec and libavutil.
    pub ffmpeg: String,
    /// Offer only this codec (`H264`, `H265`, `Av1`); empty offers all.
    pub codec: String,
    pub fps: u32,
    /// Megabits per second at 1920x1080, scaled by area.
    pub bitrate_mbps: f32,
    /// Let clients drive the windows they stream (pointer, keys, text).
    pub input: bool,
    /// Share the clipboard's text with clients, both ways.
    pub clipboard: bool,
    /// Play a client's microphone into this host's virtual microphone.
    pub microphone: bool,
    /// Where it plays (Windows: part of a virtual cable's output name);
    /// empty picks one.
    pub microphone_device: String,
    /// Reachable away from the LAN by the clients this host trusts:
    /// announces its address to Syncthing's global discovery and punches
    /// through the NAT (only addresses leave; nothing is relayed).
    pub away: bool,
    /// The UDP port it uses for that.
    pub away_port: u16,
    /// Hand a window to RDP when a client asks for it (sharp text).
    pub rdp: bool,
    /// Offer clients a private session (docs/BACKENDS.md, "A private
    /// session"): programs keep running out of sight of this computer's
    /// screen. Off unless the owner turns it on.
    pub private_session: bool,
    /// Announce this host on the local network so clients there can list it
    /// (windowcast-discovery). Off unless the owner turns it on; the beacon
    /// carries this computer's name, device id and port, and nothing else.
    pub announce: bool,
    /// Launches the client's rules give RDP, as RemoteApps of this
    /// computer's Remote Desktop (docs/BACKENDS.md, "RemoteApp"). Saved
    /// under a name of its own since 0.24.1: 0.24.0 wrote its default
    /// ("auto") into every saved configuration, which is not a choice the
    /// owner made, so it is not read back.
    #[serde(rename = "remote_app_launches")]
    pub remote_apps: RemoteAppSettings,
    /// Account sign-in (docs/ACCOUNTS.md): password sources, OIDC
    /// providers, LDAP, Kerberos, policy. Absent: only PIN-paired devices
    /// connect.
    pub accounts: Option<windowcast_accounts::Config>,
}

impl Default for HostSettings {
    fn default() -> Self {
        HostSettings {
            listen: "0.0.0.0:47100".into(),
            pairing: true,
            encoder: "auto".into(),
            ffmpeg: "auto".into(),
            codec: String::new(),
            fps: 30,
            bitrate_mbps: 8.0,
            input: true,
            clipboard: false,
            microphone: false,
            microphone_device: String::new(),
            away: false,
            away_port: windowcast_transport::remote::DEFAULT_PORT,
            rdp: true,
            private_session: false,
            announce: false,
            remote_apps: RemoteAppSettings::default(),
            accounts: None,
        }
    }
}

/// Whether launches may become RemoteApps (`windowcast_rdp::remoteapp_host`):
/// off unless chosen, so launches run on the host's own desktop.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteAppAvailability {
    /// On for Windows Server with a session free; off for Windows 10 and
    /// 11, where Remote Desktop takes over the screen.
    Auto,
    On,
    #[default]
    Off,
}

/// Which Windows user a RemoteApp logs in as.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteAppLogin {
    /// The user the client signed in as, with their own password.
    #[default]
    SignedInUser,
    /// A Windows user this host makes per account, with a password it keeps.
    HostAccount,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteAppSettings {
    pub availability: RemoteAppAvailability,
    pub login: RemoteAppLogin,
}

impl RemoteAppSettings {
    pub fn setting(self) -> windowcast_rdp::remoteapp_host::Setting {
        use windowcast_rdp::remoteapp_host::{Availability, Login, Setting};
        Setting {
            availability: match self.availability {
                RemoteAppAvailability::Auto => Availability::Auto,
                RemoteAppAvailability::On => Availability::On,
                RemoteAppAvailability::Off => Availability::Off,
            },
            login: match self.login {
                RemoteAppLogin::SignedInUser => Login::SignedInUser,
                RemoteAppLogin::HostAccount => Login::HostAccount,
            },
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientSettings {
    /// Hosts this client paired with, newest first.
    pub saved: Vec<SavedHost>,
    /// The user's backend rules (per-app overrides), before the defaults.
    pub rules: Vec<BackendRule>,
    /// Show a streamed window's dialogs, popups and menus as they open,
    /// each in its own window.
    #[serde(default = "on")]
    pub follow_popups: bool,
    /// Switch a window's carrier by itself as what it shows and the
    /// connection change.
    #[serde(default = "on")]
    pub auto_switch: bool,
    /// Send pointer and keys from the stream windows to the host.
    pub send_input: bool,
    /// Stream windows open borderless, covering their display.
    pub fullscreen: bool,
    /// The display stream windows open on, by Windows' number (1 is
    /// DISPLAY1); 0 for the primary display.
    pub display: usize,
    /// The codec to ask for (`H264`, `H265`, `Av1`); empty: the best this
    /// PC decodes.
    pub codec: String,
    /// The user's ceilings per app (bitrate, frame rate, height); the host
    /// adapts below them.
    pub limits: Vec<AppLimits>,
    /// Never look for a paired host away from the LAN when it does not
    /// answer on it.
    pub lan_only: bool,
}

/// One app's stream ceilings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppLimits {
    pub app_id: String,
    pub limits: StreamLimits,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedHost {
    pub address: String,
    pub host_id: String,
}

/// The configuration and the file it lives in.
pub struct Store {
    path: PathBuf,
    config: Mutex<Config>,
}

impl Store {
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("config.json");
        let config = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| match serde_json::from_str(&text) {
                Ok(config) => Some(config),
                Err(e) => {
                    eprintln!("ignoring {}: {e}", path.display());
                    None
                }
            })
            .unwrap_or_default();
        let store = Store {
            path,
            config: Mutex::new(config),
        };
        // An older file chose roles: client-only becomes sharing paused,
        // host or both sharing on. Saved once, without the old field.
        if let Some(roles) = store.get().legacy_roles {
            store.update(|config| {
                config.sharing = roles != Roles::Client;
                config.legacy_roles = None;
            });
        }
        store
    }

    pub fn get(&self) -> Config {
        self.config.lock().expect("config").clone()
    }

    /// Changes the configuration and saves it.
    pub fn update(&self, change: impl FnOnce(&mut Config)) {
        let mut config = self.config.lock().expect("config");
        change(&mut config);
        let text = serde_json::to_string_pretty(&*config).expect("config serializes");
        if let Err(e) = std::fs::write(&self.path, text) {
            eprintln!("could not save {}: {e}", self.path.display());
        }
    }
}

fn on() -> bool {
    true
}
