//! windowcast Windows host agent.
//!
//! Usage: `windowcast-agent-windows [--listen ADDR:PORT] [--no-pairing]
//! [--encoder auto|mf-hardware|nvenc|quicksync|amf|mf-software|openh264] [--fps N]
//! [--bitrate BPS_AT_1080P] [--microphone-device NAME] [--list-encoders]`
//! (`--microphone-device`: the virtual audio cable a client's microphone
//! plays into, part of its output's name; a known cable by default)
//! (`--listen` defaults to 0.0.0.0:47100).
//!
//! `windowcast-agent-windows pty-relay ...` is the terminal relay a host
//! running as SYSTEM starts as the signed-in user (`relay`,
//! `user_process`), not something to run by hand.

#[cfg(windows)]
fn main() {
    use windowcast_agent_windows::relay;

    // The shared library this program links must be new enough (mytop-project/tracker#1035).
    if let Some(problem) = windowcast_host::library_problem("windowcast-agent-windows") {
        eprintln!("{problem}");
        std::process::exit(1);
    }

    // Every window position, size and click this process handles — captured
    // or injected (capture.rs, input.rs) — is in physical pixels. Without
    // this, Windows scales this process's view of the desktop to its own
    // notion of 96 DPI on a scaled monitor, so captures come out blurry and
    // clicks land away from the finger or cursor they were sent for. Set
    // once, before any window or display API runs, including in the
    // `pty-relay` subprocess spawned below (it shares this entry point, and
    // while it only relays a terminal today, never a GUI one, a process
    // this inconsistent about its own DPI mode is a bug waiting for the
    // first caller that isn't).
    let _ = unsafe {
        windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        )
    };

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(relay::SUBCOMMAND) {
        let spawn = relay::parse_args(&args[1..]).unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(2);
        });
        std::process::exit(relay::serve(&spawn, std::io::stdin(), std::io::stdout()));
    }
    host(args);
}

#[cfg(windows)]
#[tokio::main]
async fn host(args: Vec<String>) {
    use std::sync::Arc;

    use windowcast_agent_windows::encoder::{self, EncoderChoice};
    use windowcast_agent_windows::user_process::{self, UserProcesses};
    use windowcast_agent_windows::{Options, WindowsSource};
    use windowcast_host::{HostConfig, DEFAULT_LISTEN};

    let mut listen = DEFAULT_LISTEN.to_owned();
    let mut pairing = true;
    let mut options = Options::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let mut value = |name: &str| {
            args.next()
                .unwrap_or_else(|| panic!("{name} needs a value"))
        };
        match arg.as_str() {
            "--listen" => listen = value("--listen"),
            "--no-pairing" => pairing = false,
            "--encoder" => options.encoder = EncoderChoice::parse(&value("--encoder")).expect(
                "--encoder is auto, mf-hardware, nvenc, quicksync, amf, mf-software or openh264",
            ),
            "--fps" => options.fps = value("--fps").parse().expect("--fps needs a number"),
            "--bitrate" => {
                options.bitrate_1080p = value("--bitrate")
                    .parse()
                    .expect("--bitrate needs a number")
            }
            "--microphone-device" => options.microphone = Some(value("--microphone-device")),
            "--list-encoders" => {
                for line in encoder::list() {
                    println!("{line}");
                }
                return;
            }
            other => panic!("unknown argument {other}"),
        }
    }

    // As SYSTEM (a host run by its service), nothing a client asks for
    // may start as SYSTEM: it starts as the user signed in at the PC.
    if user_process::running_as_system() {
        let relay = std::env::current_exe().expect("the agent's own path");
        windowcast_host::command::set_process_starter(Arc::new(UserProcesses::console_user(relay)));
    }

    let source = match WindowsSource::new(options) {
        Ok(source) => source,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let data_dir = std::env::var_os("APPDATA")
        .map(std::path::PathBuf::from)
        .expect("APPDATA must be set")
        .join("windowcast")
        .join("agent");
    let config = HostConfig {
        listen,
        pairing,
        data_dir,
    };
    // Windows over RDP too, for clients that ask (sharp text).
    let source = match windowcast_rdp::host::WithRdp::new(
        Arc::new(source),
        std::net::IpAddr::from([0, 0, 0, 0]),
    ) {
        Ok(source) => source,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = windowcast_host::run(config, Arc::new(source)).await {
        eprintln!("host stopped: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("windowcast-agent-windows runs on Windows only");
    std::process::exit(1);
}
