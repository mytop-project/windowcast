//! windowcast macOS host agent.
//!
//! Usage: `windowcast-agent-macos [--listen ADDR:PORT] [--no-pairing]
//! [--fps N] [--no-sound] [--request-permission] [--check]`
//! (`--listen` defaults to 0.0.0.0:47100).
//!
//! The Mac must give this program the Screen Recording permission before
//! any window is listed or captured. `--request-permission` asks the
//! system to offer it (the program has to be started again once it is
//! given). `--check` prints whether the permission is there and how many
//! windows could be shared, then exits; it captures nothing.

#[cfg(target_os = "macos")]
#[tokio::main]
async fn main() {
    // The shared library this program links must be new enough (mytop-project/tracker#1035).
    if let Some(problem) = windowcast_host::library_problem("windowcast-agent-macos") {
        eprintln!("{problem}");
        std::process::exit(1);
    }
    use std::sync::Arc;

    use windowcast_agent_macos::{sck, MacSource, Options};
    use windowcast_host::{HostConfig, WindowSource, DEFAULT_LISTEN};

    let mut listen = DEFAULT_LISTEN.to_owned();
    let mut pairing = true;
    let mut options = Options::default();
    let mut check = false;
    let mut request = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| {
            args.next()
                .unwrap_or_else(|| panic!("{name} needs a value"))
        };
        match arg.as_str() {
            "--listen" => listen = value("--listen"),
            "--no-pairing" => pairing = false,
            "--fps" => options.fps = value("--fps").parse().expect("--fps needs a number"),
            "--no-sound" => options.sound = false,
            "--request-permission" => request = true,
            "--check" => check = true,
            other => panic!("unknown argument {other}"),
        }
    }

    let source = MacSource::new(options);
    if request && !sck::permitted() {
        sck::request_permission();
        println!("asked macOS for the Screen Recording permission; start the agent again once it is given");
    }
    if check {
        let permitted = sck::permitted();
        println!(
            "screen recording permission: {}",
            if permitted { "given" } else { "not given" }
        );
        if permitted {
            let windows = tokio::task::spawn_blocking(move || source.list_windows())
                .await
                .expect("listing windows");
            println!("shareable windows: {}", windows.len());
        }
        return;
    }
    if !sck::permitted() {
        eprintln!("{}", sck::NOT_PERMITTED);
    }

    let data_dir = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .expect("HOME must be set")
        .join("Library")
        .join("Application Support")
        .join("windowcast")
        .join("agent");
    let config = HostConfig {
        listen,
        pairing,
        data_dir,
    };
    if let Err(e) = windowcast_host::run(config, Arc::new(source)).await {
        eprintln!("host stopped: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("windowcast-agent-macos runs on macOS only");
    std::process::exit(1);
}
