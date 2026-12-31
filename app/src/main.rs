//! windowcast's reference application: the minimal, complete demonstration
//! of the library. Like Parsec, one app does both jobs with no mode to
//! pick: it shares this computer in the background, and its window lists
//! your other computers to connect to. Closing the window leaves it in the
//! tray, still sharing; it starts with the computer unless that is turned
//! off. Product features belong in the library; this app only exercises
//! them.
//!
//! - The window: "This computer" at the top (shared or paused, and why
//!   not when it cannot be, the pairing PIN, the approved devices), and
//!   your computers below: pairing by address and PIN, saved hosts, a
//!   host's windows with a backend rule per app, stream window placement,
//!   input switch, each stream's statistics, clipboard, a session log.
//! - Settings: how this computer is shared (encoder, codec, frame rate and
//!   bitrate, live; input and clipboard switches; live streams; clients;
//!   accounts) and whether the app starts with the computer.
//! - Stream windows show only the streamed window: decoded on the GPU and
//!   presented natively (client-windows). F11 toggles fullscreen.
//!
//! Usage: `windowcast-app [--data-dir DIR] [--listen ADDR:PORT] [--no-window]
//! [--connect ADDR [--pin PIN] [--stream APP_OR_TITLE] [--fullscreen]
//! [--display N] [--codec h264|h265|av1]]`
//! or `windowcast-app --open-pairing [--data-dir DIR]`
//! or `windowcast-app secure-screen install|enable|disable|uninstall|status`
//!
//! `--no-window` starts in the tray (how the app starts with the
//! computer); with no tray it shares without a window and prints the PIN.
//! A second launch on the same data folder shows the running app's window
//! and ends. `--open-pairing` asks the running app for a new PIN (pairing
//! closes once a client pairs) and ends; the PIN shows in its window, or
//! its output without one. `--connect` connects out from the command line
//! without sharing; with `--stream` it streams one window: only its stream
//! window opens, and the program ends when it is closed. The older
//! `--role host|client|both` is still taken: `client` leaves sharing off
//! for that run.

mod autostart;
mod client;
mod config;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod guest;
mod gui;
mod host;
mod instance;
mod platform;
mod secure_screen;
mod shared;
mod terminal;
mod tray;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use config::{Roles, Store};
use instance::Request;
use shared::{Shared, Sharing};
use tray::{Event, Events, Tray};

fn usage() -> ! {
    eprintln!(
        "usage: windowcast-app [--data-dir DIR] [--listen ADDR:PORT] [--no-window]\n\
         \x20                     [--connect ADDR [--pin PIN] [--stream APP_OR_TITLE] [--fullscreen] [--display N] [--codec h264|h265|av1]]\n\
         \x20      windowcast-app --open-pairing [--data-dir DIR]"
    );
    std::process::exit(2);
}

#[derive(Default)]
struct Args {
    roles: Option<Roles>,
    data_dir: Option<PathBuf>,
    listen: Option<String>,
    no_window: bool,
    open_pairing: bool,
    connect: Option<String>,
    pin: Option<String>,
    stream: Option<String>,
    overrides: client::Overrides,
}

fn parse() -> Args {
    let mut parsed = Args::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| usage());
        match arg.as_str() {
            "--role" => parsed.roles = Some(Roles::parse(&value()).unwrap_or_else(|| usage())),
            "--data-dir" => parsed.data_dir = Some(PathBuf::from(value())),
            "--listen" => parsed.listen = Some(value()),
            "--no-window" => parsed.no_window = true,
            "--open-pairing" => parsed.open_pairing = true,
            "--connect" => parsed.connect = Some(value()),
            "--pin" => parsed.pin = Some(value()),
            "--stream" => parsed.stream = Some(value()),
            "--fullscreen" => parsed.overrides.fullscreen = Some(true),
            "--display" => {
                parsed.overrides.display = Some(value().parse().unwrap_or_else(|_| usage()))
            }
            "--codec" => {
                parsed.overrides.codec = Some(
                    match value().to_ascii_lowercase().as_str() {
                        "h264" => "H264",
                        "h265" | "hevc" => "H265",
                        "av1" => "Av1",
                        _ => usage(),
                    }
                    .to_owned(),
                )
            }
            _ => usage(),
        }
    }
    parsed
}

fn main() {
    // The shared library this program links must be new enough (mytop-project/tracker#1035).
    if let Some(problem) = onii_windowcast_rs::library_problem("Windowcast") {
        eprintln!("{problem}");
        std::process::exit(1);
    }
    let command: Vec<String> = std::env::args().skip(1).collect();
    if command.first().map(String::as_str) == Some("secure-screen") {
        if let Err(error) = secure_screen::run(&command[1..]) {
            eprintln!("windowcast-app: {error}");
            std::process::exit(1);
        }
        return;
    }
    platform::init();
    #[cfg(target_os = "linux")]
    if matches!(
        command.first().map(String::as_str),
        Some("--guest-windows" | "--guest-window")
    ) {
        if let Err(error) = run_guest(&command) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    let args = parse();
    let data_dir = args.data_dir.clone().unwrap_or_else(app_dir);
    if let Err(e) = std::fs::create_dir_all(&data_dir) {
        eprintln!("cannot use {}: {e}", data_dir.display());
        std::process::exit(1);
    }
    if args.open_pairing {
        match instance::request(&data_dir, Request::OpenPairing) {
            Ok(()) => {
                println!(
                    "asked the app running on {} to open pairing; its new PIN shows in its window or output",
                    data_dir.display()
                );
                return;
            }
            Err(e) => {
                eprintln!("cannot ask the app: {e}");
                std::process::exit(1);
            }
        }
    }
    // Connecting out from the command line runs beside the app, if it is
    // running: it neither shares this computer nor takes requests.
    let from_command_line = args.connect.is_some();
    if !from_command_line {
        let asked = if args.no_window {
            Request::Ping
        } else {
            Request::Show
        };
        if instance::request(&data_dir, asked).is_ok() {
            if !args.no_window {
                println!("windowcast is already running; its window is open");
            }
            return;
        }
    }
    let store = Arc::new(Store::load(&data_dir));
    let config = store.get();
    let listen = args.listen.clone().unwrap_or(config.host.listen.clone());
    let share = config.sharing && args.roles != Some(Roles::Client);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let manages_autostart = !from_command_line && args.data_dir.is_none();
    if manages_autostart {
        if let Err(e) = autostart::set(config.start_at_login) {
            eprintln!("start with the computer: {e}");
        }
    }
    let sharing = if from_command_line {
        Sharing::Unavailable("connecting from the command line".into())
    } else if shared::agent_service_running() {
        println!("the windowcast agent service shares this computer");
        Sharing::Service
    } else {
        match host::HostRole::start(
            runtime.handle().clone(),
            Arc::clone(&store),
            &data_dir,
            listen,
            share,
        ) {
            Ok(host) => Sharing::Host(host),
            Err(e) => {
                eprintln!("sharing this computer: {e}");
                Sharing::Unavailable(e)
            }
        }
    };
    let client = client::ClientRole::start(Arc::clone(&store), &data_dir);
    if let Err(e) = &client {
        eprintln!("connecting out: {e}");
    }

    if let (Ok(client), Some(address)) = (&client, &args.connect) {
        client.set_overrides(args.overrides.clone());
        if let Err(e) = client.connect(address, args.pin.as_deref()) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        if let Some(wanted) = &args.stream {
            stream_from_command_line(client, wanted);
            return;
        }
    }

    let events = Arc::new(Events::new());
    let tray = (!from_command_line)
        .then(|| {
            let sharing = match &sharing {
                Sharing::Host(host) => host.sharing().ok(),
                _ => None,
            };
            Tray::start(runtime.handle(), Arc::clone(&events), sharing)
        })
        .flatten();
    let shared = Arc::new(Shared {
        store,
        sharing,
        client: Some(client),
        events,
        tray: std::sync::Mutex::new(tray),
        manages_autostart,
    });
    if !from_command_line {
        let requests = Arc::clone(&shared);
        let served = instance::serve(&data_dir, move |request| match request {
            Request::Show => {
                requests.events.send(Event::Open);
                true
            }
            Request::Ping => true,
            Request::OpenPairing => match requests.host() {
                Some(host) => {
                    host.pairing(true);
                    true
                }
                None => false,
            },
        });
        if let Err(e) = served {
            eprintln!("cannot take requests from other launches: {e}");
        }
    }

    if args.no_window && !shared.has_tray() {
        // No window and no tray: share until the process is ended (the
        // host prints its PIN).
        if shared.host().is_none() {
            std::process::exit(1);
        }
        loop {
            std::thread::park();
        }
    }
    let mut show = !args.no_window;
    loop {
        if show {
            match gui::run(&shared) {
                Ok(gui::Closed::Quit) => break,
                Ok(gui::Closed::Window) => {}
                Err(e) => {
                    eprintln!("window: {e}");
                    break;
                }
            }
            if !shared.has_tray() {
                break;
            }
            show = false;
        }
        match shared.events.next() {
            Event::Open => show = true,
            Event::Pause(pause) => {
                if let Err(e) = shared.set_sharing(!pause) {
                    eprintln!("{e}");
                }
            }
            Event::Quit => break,
        }
    }
    // Take the tray icon down before going.
    shared.close_tray();
    std::process::exit(0);
}

/// Streams the host window whose app id is `wanted`, or whose title
/// contains it, and returns when its stream window is closed.
fn stream_from_command_line(client: &Arc<client::ClientRole>, wanted: &str) {
    let windows = client.wait_for_windows(Duration::from_secs(10));
    let lower = wanted.to_lowercase();
    let Some(window) = windows
        .iter()
        .find(|w| w.app_id.eq_ignore_ascii_case(wanted))
        .or_else(|| {
            windows
                .iter()
                .find(|w| w.title.to_lowercase().contains(&lower))
        })
    else {
        eprintln!("the host has no window called {wanted}");
        std::process::exit(1);
    };
    show_window(client, window, false);
}

fn show_window(
    client: &Arc<client::ClientRole>,
    window: &windowcast_protocol::WindowInfo,
    as_guest: bool,
) {
    // A guest's stdout is JSON lines only; its human lines go to stderr.
    let mut output = guest::Output::new(as_guest, std::io::stdout(), std::io::stderr());
    output.note(&format!("streaming {} ({})", window.title, window.app_id));
    if let Err(e) = client.start_stream(window.id.0) {
        eprintln!("{e}");
        std::process::exit(1);
    }
    let mut reported = std::time::Instant::now();
    #[cfg(target_os = "linux")]
    let mut last_status = None;
    #[cfg(target_os = "linux")]
    let player_missing = as_guest && !guest::player_available(std::env::var_os("PATH").as_deref());
    while client.streaming() {
        std::thread::sleep(Duration::from_millis(200));
        // A guest window's sound and input, as one JSON line each time
        // they change: what was asked, and what the host actually allows.
        #[cfg(target_os = "linux")]
        if as_guest {
            let (input, mut audio) = client.guest_status();
            // Sound was asked for, none has played, and `pacat` is not
            // there: say so now rather than wait for a packet.
            if player_missing && audio == guest::AudioState::Waiting {
                audio = guest::AudioState::Failed(
                    "cannot play sound: pacat (PulseAudio utilities) not found in PATH".into(),
                );
            }
            let status = guest::report(&input, &audio);
            if last_status.as_ref() != Some(&status) {
                output.json(&status);
                last_status = Some(status);
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = as_guest;
        if reported.elapsed() >= Duration::from_secs(5) {
            reported = std::time::Instant::now();
            for stream in client.snapshot().streams {
                let s = stream.stats;
                output.note(&format!(
                    "{:?} {:?} via {}: {:?} {:.1} fps, {:.2} Mbit/s, {} keyframes, decode and present {:.1} ms, resets {}{}",
                    stream.backend,
                    stream.codec,
                    s.decoder,
                    s.size,
                    s.fps,
                    s.mbps,
                    s.keyframes,
                    s.latency_ms,
                    s.resets,
                    s.error.map(|e| format!(", error: {e}")).unwrap_or_default()
                ));
            }
        }
    }
    for line in client.snapshot().log {
        output.note(&line);
    }
    client.disconnect();
}

#[cfg(target_os = "linux")]
fn run_guest(command: &[String]) -> Result<(), String> {
    let command = guest::parse(command)?;
    let (address, requested) = match &command {
        guest::Command::List { address } => (*address, guest::Requested::default()),
        guest::Command::Show {
            address, requested, ..
        } => (*address, *requested),
    };
    let dir = app_dir();
    let client = client::ClientRole::start(Arc::new(Store::load(&dir)), &dir)?;
    client.connect_guest(address, requested)?;
    let windows = client.wait_for_windows(Duration::from_secs(10));
    let host_id = client.snapshot().host_id.ok_or("guest disconnected")?;
    match command {
        guest::Command::Show {
            host_id: expected,
            window: id,
            ..
        } => {
            // The identity is checked before anything is streamed, and a
            // refusal ends the connection.
            if !guest::same_host(expected, &host_id) {
                client.disconnect();
                return Err("guest identity changed".into());
            }
            let window = windows
                .iter()
                .find(|w| w.id.0 == id && guest::selectable(w))
                .ok_or("guest window unavailable")?;
            show_window(&client, window, true);
        }
        guest::Command::List { .. } => {
            println!("{}", guest::listing(&host_id, &windows));
            client.disconnect();
        }
    }
    Ok(())
}

/// windowcast's own folder on this computer (`%APPDATA%\windowcast\app` on
/// Windows, else `$XDG_CONFIG_HOME/windowcast/app` or `~/.config/windowcast/app`):
/// the folder holding the shared library's computer folder, so the host's
/// identity lives where every program that hosts looks for it.
fn app_dir() -> std::path::PathBuf {
    let host = onii_windowcast_rs::computer_dir();
    host.parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or(host)
}
