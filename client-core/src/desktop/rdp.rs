//! A certificate-pinned RDP remote login with framebuffer presentation.
//!
//! RDP can create or resume a separate operating-system session. Callers use
//! this adapter for a remote login, never as a fallback for a live console.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::time::Duration;

use windowcast_protocol::{InputEvent, PointerButton, WindowId};
use windowcast_rdp::client::{connect, ClientConfig, RdpStream, RgbaPicture};

use super::{DesktopInput, Picture, Requirements};

// RdpStream::input routes desktop input to the framebuffer and ignores the
// window ID carried by the shared protocol's pointer messages.
const DESKTOP: WindowId = WindowId(0);

/// A remote login endpoint with a certificate fingerprint obtained through
/// prior verification. Constructing this value performs no network I/O.
pub struct RemoteLoginEndpoint {
    address: SocketAddr,
    server_name: String,
    fingerprint: [u8; 32],
}

/// Credentials supplied for a particular login or reconnect.
pub struct Login<'a> {
    pub username: &'a str,
    pub password: &'a str,
    pub domain: Option<&'a str>,
}

impl RemoteLoginEndpoint {
    pub fn new(address: SocketAddr, server_name: String, fingerprint: [u8; 32]) -> Self {
        Self {
            address,
            server_name,
            fingerprint,
        }
    }

    /// Opens an OS login. The RDP client verifies the pinned TLS certificate
    /// before it authenticates using CredSSP.
    pub fn open(
        &self,
        login: Login<'_>,
        size: (u16, u16),
        requirements: Requirements,
    ) -> Result<RemoteLogin, String> {
        let config = self.connection_config(login, size, requirements)?;
        let stream = connect(&config).map_err(|error| format!("RDP remote login: {error}"))?;
        Ok(RemoteLogin {
            stream: Some(stream),
            last_picture: 0,
            input_allowed: requirements.input,
            keys: HashSet::new(),
            buttons: HashSet::new(),
        })
    }

    fn connection_config(
        &self,
        login: Login<'_>,
        size: (u16, u16),
        requirements: Requirements,
    ) -> Result<ClientConfig, String> {
        if requirements.audio {
            return Err("RDP remote login does not currently provide audio.".into());
        }
        if size.0 == 0 || size.1 == 0 {
            return Err("RDP remote login needs a nonzero desktop size.".into());
        }
        if self.address.port() == 0 || self.server_name.trim().is_empty() {
            return Err("RDP remote login needs a host name and a nonzero port.".into());
        }
        Ok(ClientConfig {
            address: self.address,
            server_name: self.server_name.clone(),
            username: login.username.to_owned(),
            password: login.password.to_owned(),
            domain: login.domain.map(str::to_owned),
            size,
            pinned: Some(self.fingerprint),
            remote_app: None,
        })
    }
}

/// The currently attached RDP session. Dropping the viewer disconnects it.
pub struct RemoteLogin {
    stream: Option<RdpStream>,
    last_picture: u64,
    input_allowed: bool,
    keys: HashSet<u32>,
    buttons: HashSet<PointerButton>,
}

impl RemoteLogin {
    /// Polls for the newest framebuffer without waiting for the network.
    pub fn next_picture(&mut self) -> Result<Option<Picture>, String> {
        let Some(stream) = &self.stream else {
            return Ok(None);
        };
        let Some((sequence, picture)) = stream.picture_after(self.last_picture, Duration::ZERO)
        else {
            return Ok(None);
        };
        self.last_picture = sequence;
        rgb_picture(picture).map(Some)
    }

    pub fn ended(&self) -> bool {
        self.stream
            .as_ref()
            .is_none_or(|stream| stream.ended.load(Ordering::Acquire))
    }

    pub fn input(&mut self, input: DesktopInput) {
        let Some(stream) = self
            .stream
            .as_ref()
            .filter(|stream| self.input_allowed && !stream.ended.load(Ordering::Acquire))
        else {
            return;
        };
        let event = match input {
            DesktopInput::PointerTo { x, y } if x.is_finite() && y.is_finite() => {
                InputEvent::PointerMove {
                    window: DESKTOP,
                    x: x.clamp(0.0, 1.0),
                    y: y.clamp(0.0, 1.0),
                }
            }
            DesktopInput::Button { button, pressed } => InputEvent::PointerButton {
                window: DESKTOP,
                button,
                pressed,
            },
            DesktopInput::Scroll { dx, dy } if dx.is_finite() && dy.is_finite() => {
                InputEvent::PointerScroll {
                    window: DESKTOP,
                    dx,
                    dy,
                }
            }
            DesktopInput::Key { keycode, pressed } => InputEvent::Key { keycode, pressed },
            _ => return,
        };
        if !stream.input(event.clone()) {
            return;
        }
        match event {
            InputEvent::PointerButton {
                button, pressed, ..
            } => {
                hold(&mut self.buttons, button, pressed);
            }
            InputEvent::Key { keycode, pressed } => {
                hold(&mut self.keys, keycode, pressed);
            }
            _ => {}
        }
    }

    /// Enqueues releases for keys and buttons this viewer pressed.
    /// Call on focus loss while the connection is still active.
    pub fn release_input(&mut self) {
        if let Some(stream) = &self.stream {
            for keycode in self.keys.drain() {
                stream.input(InputEvent::Key {
                    keycode,
                    pressed: false,
                });
            }
            for button in self.buttons.drain() {
                stream.input(InputEvent::PointerButton {
                    window: DESKTOP,
                    button,
                    pressed: false,
                });
            }
        }
    }

    /// Drops the viewer connection without requesting OS logoff.
    pub fn disconnect(&mut self) {
        self.release_input();
        drop(self.stream.take());
    }
}

impl Drop for RemoteLogin {
    fn drop(&mut self) {
        self.disconnect();
    }
}

fn hold<T: Eq + std::hash::Hash>(held: &mut HashSet<T>, key: T, pressed: bool) {
    if pressed {
        held.insert(key);
    } else {
        held.remove(&key);
    }
}

fn rgb_picture(picture: RgbaPicture) -> Result<Picture, String> {
    let width = picture.width as usize;
    let height = picture.height as usize;
    let pixels = width
        .checked_mul(height)
        .filter(|pixels| *pixels > 0)
        .ok_or("RDP returned an invalid framebuffer size.")?;
    if pixels.checked_mul(4) != Some(picture.data.len()) {
        return Err("RDP returned a framebuffer of the wrong length.".into());
    }
    let mut rgb = Vec::with_capacity(pixels * 3);
    for pixel in picture.data.chunks_exact(4) {
        rgb.extend_from_slice(&pixel[..3]);
    }
    Ok(Picture {
        size: [width, height],
        rgb,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint() -> RemoteLoginEndpoint {
        RemoteLoginEndpoint::new(
            ([127, 0, 0, 1], 3389).into(),
            "example.test".into(),
            [7; 32],
        )
    }

    fn login() -> Login<'static> {
        Login {
            username: "fixture",
            password: "fixture",
            domain: Some("example"),
        }
    }

    #[test]
    fn remote_login_always_pins_the_certificate_and_requests_an_os_desktop() {
        let config = endpoint()
            .connection_config(
                login(),
                (1280, 720),
                Requirements {
                    audio: false,
                    input: false,
                },
            )
            .unwrap();
        assert_eq!(config.pinned, Some([7; 32]));
        assert!(config.remote_app.is_none());
    }

    #[test]
    fn audio_requirement_is_refused_before_connecting() {
        let result = endpoint().open(login(), (1280, 720), Requirements::default());
        assert!(matches!(result, Err(error) if error.contains("audio")));
    }

    #[test]
    fn framebuffer_retains_dimensions_and_drops_alpha() {
        let picture = rgb_picture(RgbaPicture {
            width: 2,
            height: 1,
            data: vec![1, 2, 3, 255, 4, 5, 6, 0],
        })
        .unwrap();
        assert_eq!(picture.size, [2, 1]);
        assert_eq!(picture.rgb, [1, 2, 3, 4, 5, 6]);
        assert!(rgb_picture(RgbaPicture {
            width: 2,
            height: 1,
            data: vec![0; 4],
        })
        .is_err());
    }
}
