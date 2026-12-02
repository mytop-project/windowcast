//! Local GameStream fixture for the standalone viewer. Streams a synthetic
//! test pattern and tone, never a real desktop. Enter the viewer's PIN on stdin.

use std::io::{self, BufRead};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use windowcast_cli_tools::testpattern::TestPatternWithTone;
use windowcast_gamestream::client::HTTP_PORT;
use windowcast_gamestream::server::GameStreamServer;
use windowcast_gamestream::windows::WindowApps;
use windowcast_host::audio::AudioSource;
use windowcast_host::{FrameSource, WindowSource};
use windowcast_protocol::{InputEvent, VideoCodec, WindowId, WindowInfo};

struct DesktopPattern;

impl WindowSource for DesktopPattern {
    fn list_windows(&self) -> Vec<WindowInfo> {
        let mut windows = TestPatternWithTone.list_windows();
        for window in &mut windows {
            window.title = "Desktop".into();
        }
        windows
    }

    fn encoders(&self) -> Vec<VideoCodec> {
        TestPatternWithTone.encoders()
    }

    fn open(&self, window: WindowId, codec: VideoCodec) -> Result<Box<dyn FrameSource>, String> {
        TestPatternWithTone.open(window, codec)
    }

    fn open_audio(&self, window: WindowId) -> Option<Result<Box<dyn AudioSource>, String>> {
        TestPatternWithTone.open_audio(window)
    }

    fn input(&self, event: &InputEvent, _: Option<WindowId>) {
        println!("Fixture input: {event:?}");
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let data = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or("Pass a fixture data directory")?,
    );
    let server = GameStreamServer::open(
        "Windowcast synthetic desktop fixture",
        &data,
        Arc::new(WindowApps(Arc::new(DesktopPattern))),
    )?;
    let http = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, HTTP_PORT)).await?;
    let https = TcpListener::bind("127.0.0.1:0").await?;
    let rtsp = TcpListener::bind("127.0.0.1:0").await?;
    let pairing = Arc::clone(&server);
    std::thread::spawn(move || {
        for pin in io::stdin().lock().lines().map_while(Result::ok) {
            for _ in 0..100 {
                if pairing.enter_pin(pin.trim(), None) {
                    println!("Fixture paired");
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    });
    println!("Synthetic desktop fixture ready on 127.0.0.1");
    server.serve(http, https, rtsp).await?;
    Ok(())
}
