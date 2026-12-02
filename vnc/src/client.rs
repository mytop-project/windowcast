//! Inbound RFB 3.8 viewer over a caller-authenticated channel.
//!
//! Establish and verify the peer first (for example with pinned TLS or a
//! verified SSH tunnel), then pass that channel to the viewer. The RFB
//! password authenticates the viewer; it does not authenticate the server.
//! Blocking channels should have read/write deadlines configured by the caller.

use std::collections::BTreeSet;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

const VERSION: &[u8; 12] = b"RFB 003.008\n";
const MAX_PIXELS: usize = 16_777_216;
const MAX_TEXT: usize = 1_048_576;
const DESKTOP_SIZE: i32 = -223;
const PIXEL_FORMAT: [u8; 16] = [32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 0, 8, 16, 0, 0, 0];

/// The underlying channel must already authenticate the intended RFB server,
/// including the endpoint behind any tunnel. The library opens no raw socket.
pub struct VerifiedChannel<T>(T);

impl<T> VerifiedChannel<T> {
    /// Attests that the caller has verified the channel's peer out of band.
    pub fn from_authenticated_transport(transport: T) -> Self {
        Self(transport)
    }
}

type TlsStream = StreamOwned<ClientConnection, TcpStream>;

/// An explicit TLS-wrapped RFB endpoint. The configured trust anchor and
/// server name must belong to the intended desktop. The endpoint speaks TLS
/// immediately, as with a dedicated TLS listener forwarding to a VNC server.
pub struct TlsEndpoint {
    address: SocketAddr,
    name: ServerName<'static>,
    config: Arc<ClientConfig>,
}

impl TlsEndpoint {
    pub fn new(address: SocketAddr, name: String, trust_anchor_der: Vec<u8>) -> io::Result<Self> {
        if address.port() == 0 {
            return Err(invalid("RFB TLS requires a nonzero port"));
        }
        let name = ServerName::try_from(name).map_err(io::Error::other)?;
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(trust_anchor_der))
            .map_err(io::Error::other)?;
        let config =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(io::Error::other)?
                .with_root_certificates(roots)
                .with_no_client_auth();
        Ok(Self {
            address,
            name,
            config: Arc::new(config),
        })
    }

    /// Complete TLS verification before attempting RFB negotiation or sending
    /// the viewer's password. There is no plaintext or system-root fallback.
    pub fn open(&self, password: Option<&[u8]>) -> io::Result<Viewer<TlsStream>> {
        let timeout = Duration::from_secs(3);
        let mut tcp = TcpStream::connect_timeout(&self.address, timeout)?;
        tcp.set_read_timeout(Some(timeout))?;
        tcp.set_write_timeout(Some(timeout))?;
        let mut connection = ClientConnection::new(Arc::clone(&self.config), self.name.clone())
            .map_err(io::Error::other)?;
        while connection.is_handshaking() {
            connection.complete_io(&mut tcp)?;
        }
        Viewer::connect(
            VerifiedChannel::from_authenticated_transport(StreamOwned::new(connection, tcp)),
            password,
        )
    }
}

/// A persistent RGBA framebuffer, updated as RFB rectangles arrive.
pub struct Framebuffer {
    pub width: u16,
    pub height: u16,
    pub rgba: Vec<u8>,
}

impl Framebuffer {
    fn new(width: u16, height: u16) -> io::Result<Self> {
        let pixels = usize::from(width) * usize::from(height);
        if pixels == 0 || pixels > MAX_PIXELS {
            return Err(invalid("RFB framebuffer size is out of range"));
        }
        let mut rgba = vec![0; pixels * 4];
        for pixel in rgba.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }
}

pub struct Viewer<T> {
    channel: T,
    name: String,
    frame: Framebuffer,
    keys: BTreeSet<u32>,
    pointer: (u16, u16),
    buttons: u8,
    incremental: bool,
}

impl<T: Read + Write> Viewer<T> {
    /// RFB 3.8 over a verified channel. Providing a password requires VNC
    /// Authentication; absence requires the server to accept no additional
    /// RFB authentication on top of the verified channel.
    pub fn connect(channel: VerifiedChannel<T>, password: Option<&[u8]>) -> io::Result<Self> {
        let mut channel = channel.0;
        let version = read::<12>(&mut channel)?;
        if &version != VERSION {
            return Err(invalid("expected RFB 3.8"));
        }

        write(&mut channel, VERSION)?;
        let choice = if password.is_some() { 2 } else { 1 };
        let count = usize::from(read::<1>(&mut channel)?[0]);
        if count == 0 {
            return Err(invalid("RFB server offered no authentication methods"));
        }
        let mut methods = [0; 255];
        channel.read_exact(&mut methods[..count])?;
        if !methods[..count].contains(&choice) {
            return Err(invalid(
                "RFB server does not offer the requested authentication method",
            ));
        }
        write(&mut channel, &[choice])?;
        if let Some(password) = password {
            let challenge = read::<16>(&mut channel)?;
            write(
                &mut channel,
                &crate::vnc_auth_response(password, &challenge),
            )?;
        }
        if read::<4>(&mut channel)? != [0; 4] {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "RFB authentication refused",
            ));
        }

        // Ask to share a desktop rather than disconnecting other viewers.
        write(&mut channel, &[1])?;
        let init = read::<24>(&mut channel)?;
        let frame = Framebuffer::new(
            u16::from_be_bytes([init[0], init[1]]),
            u16::from_be_bytes([init[2], init[3]]),
        )?;
        let name = String::from_utf8_lossy(&read_text(
            &mut channel,
            u32::from_be_bytes(init[20..24].try_into().unwrap()),
        )?)
        .into_owned();

        let mut format = [0; 20];
        format[4..].copy_from_slice(&PIXEL_FORMAT);
        write(&mut channel, &format)?;
        // Raw and DesktopSize only.
        write(&mut channel, &[2, 0, 0, 2, 0, 0, 0, 0, 255, 255, 255, 33])?;
        Ok(Self {
            channel,
            frame,
            name,
            keys: BTreeSet::new(),
            pointer: (0, 0),
            buttons: 0,
            incremental: false,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Requests the framebuffer and waits for one update. After resizing a
    /// full refresh is requested to repopulate the new framebuffer.
    pub fn next_frame(&mut self) -> io::Result<&Framebuffer> {
        let mut request = [3, u8::from(self.incremental), 0, 0, 0, 0, 0, 0, 0, 0];
        request[6..8].copy_from_slice(&self.frame.width.to_be_bytes());
        request[8..].copy_from_slice(&self.frame.height.to_be_bytes());
        write(&mut self.channel, &request)?;
        loop {
            match read::<1>(&mut self.channel)?[0] {
                0 => break,
                2 => {} // Bell.
                3 => {
                    let header = read::<7>(&mut self.channel)?;
                    let length = u32::from_be_bytes(header[3..7].try_into().unwrap());
                    read_text(&mut self.channel, length)?; // Clipboard is deliberately off.
                }
                _ => return Err(invalid("unsupported RFB server message")),
            }
        }

        let header = read::<3>(&mut self.channel)?;
        let count = u16::from_be_bytes([header[1], header[2]]);
        self.incremental = true;
        for index in 0..count {
            let rect = read::<12>(&mut self.channel)?;
            let x = u16::from_be_bytes([rect[0], rect[1]]);
            let y = u16::from_be_bytes([rect[2], rect[3]]);
            let width = u16::from_be_bytes([rect[4], rect[5]]);
            let height = u16::from_be_bytes([rect[6], rect[7]]);
            match i32::from_be_bytes(rect[8..12].try_into().unwrap()) {
                0 => self.raw(x, y, width, height)?,
                DESKTOP_SIZE if index + 1 == count && x == 0 && y == 0 => {
                    self.frame = Framebuffer::new(width, height)?;
                    self.incremental = false;
                }
                _ => return Err(invalid("unsupported or out-of-order RFB rectangle")),
            }
        }
        Ok(&self.frame)
    }

    fn raw(&mut self, x: u16, y: u16, width: u16, height: u16) -> io::Result<()> {
        if x.checked_add(width)
            .is_none_or(|right| right > self.frame.width)
            || y.checked_add(height)
                .is_none_or(|bottom| bottom > self.frame.height)
            || width == 0
            || height == 0
        {
            return Err(invalid("RFB rectangle is outside the framebuffer"));
        }
        let stride = usize::from(self.frame.width) * 4;
        let left = usize::from(x) * 4;
        let right = left + usize::from(width) * 4;
        for row in self
            .frame
            .rgba
            .chunks_exact_mut(stride)
            .skip(usize::from(y))
            .take(usize::from(height))
        {
            self.channel.read_exact(&mut row[left..right])?;
            for pixel in row[left..right].chunks_exact_mut(4) {
                pixel[3] = 255;
            }
        }
        Ok(())
    }

    /// Sends an X keysym, as specified by RFB.
    pub fn key(&mut self, keysym: u32, down: bool) -> io::Result<()> {
        let mut bytes = [4, u8::from(down), 0, 0, 0, 0, 0, 0];
        bytes[4..].copy_from_slice(&keysym.to_be_bytes());
        write(&mut self.channel, &bytes)?;
        if down {
            self.keys.insert(keysym);
        } else {
            self.keys.remove(&keysym);
        }
        Ok(())
    }

    /// Sends framebuffer pixel coordinates and the RFB pointer button mask.
    pub fn pointer(&mut self, x: u16, y: u16, buttons: u8) -> io::Result<()> {
        let x = x.min(self.frame.width - 1);
        let y = y.min(self.frame.height - 1);
        let [xh, xl] = x.to_be_bytes();
        let [yh, yl] = y.to_be_bytes();
        write(&mut self.channel, &[5, buttons, xh, xl, yh, yl])?;
        self.pointer = (x, y);
        self.buttons = buttons;
        Ok(())
    }

    /// Release held input before leaving or switching away from this viewer.
    pub fn release_input(&mut self) -> io::Result<()> {
        while let Some(keysym) = self.keys.first().copied() {
            self.key(keysym, false)?;
        }
        if self.buttons != 0 {
            self.pointer(self.pointer.0, self.pointer.1, 0)?;
        }
        Ok(())
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn read<const N: usize>(channel: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    channel.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_text(channel: &mut impl Read, length: u32) -> io::Result<Vec<u8>> {
    if u64::from(length) > MAX_TEXT as u64 {
        return Err(invalid("RFB text field exceeds the size limit"));
    }
    let mut bytes = vec![0; length as usize];
    channel.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn write(channel: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    channel.write_all(bytes)?;
    channel.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct Wire {
        reply: Cursor<Vec<u8>>,
        request: Vec<u8>,
    }

    impl Read for Wire {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            self.reply.read(bytes)
        }
    }

    impl Write for Wire {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.request.write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn fixture() -> Vec<u8> {
        let mut bytes = VERSION.to_vec();
        bytes.extend_from_slice(&[1, 1, 0, 0, 0, 0, 0, 2, 0, 1]);
        bytes.extend_from_slice(&PIXEL_FORMAT);
        bytes.extend_from_slice(&[0, 0, 0, 3, b'V', b'M', b'1']);
        bytes
    }

    fn rectangle(frame: &mut Vec<u8>, x: u16, width: u16, encoding: i32, pixels: &[u8]) {
        frame.extend_from_slice(&[0, 0, 0, 1]);
        for value in [x, 0, width, 1] {
            frame.extend_from_slice(&value.to_be_bytes());
        }
        frame.extend_from_slice(&encoding.to_be_bytes());
        frame.extend_from_slice(pixels);
    }

    fn trusted(reply: Vec<u8>) -> VerifiedChannel<Wire> {
        VerifiedChannel::from_authenticated_transport(Wire {
            reply: Cursor::new(reply),
            request: Vec::new(),
        })
    }

    #[test]
    fn tls_checks_the_configured_identity_before_rfb() {
        use rustls::pki_types::PrivatePkcs8KeyDer;
        use rustls::{ServerConfig, ServerConnection};
        use std::net::TcpListener;

        let generated = rcgen::generate_simple_self_signed(vec!["desktop.test".into()]).unwrap();
        let cert = generated.cert.der().clone();
        let key = PrivatePkcs8KeyDer::from(generated.key_pair.serialize_der());
        let config =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert.clone()], key.into())
                .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let config = Arc::new(config);
            for expected in [true, false] {
                let (mut tcp, _) = listener.accept().unwrap();
                tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut connection = ServerConnection::new(Arc::clone(&config)).unwrap();
                let result = connection.complete_io(&mut tcp);
                assert_eq!(result.is_ok(), expected);
                if expected {
                    let mut stream = StreamOwned::new(connection, tcp);
                    write(&mut stream, &fixture()).unwrap();
                    // Version, chosen security, share flag and the format messages.
                    let _ = read::<46>(&mut stream).unwrap();
                }
            }
        });
        let good = TlsEndpoint::new(address, "desktop.test".into(), cert.to_vec()).unwrap();
        assert_eq!(good.open(None).unwrap().name(), "VM1");
        let wrong = TlsEndpoint::new(address, "wrong.test".into(), cert.to_vec()).unwrap();
        assert!(wrong.open(None).is_err());
        server.join().unwrap();
    }

    #[test]
    fn framebuffer_updates_resize_and_held_input_release() {
        let mut reply = fixture();
        rectangle(&mut reply, 0, 2, 0, &[255, 0, 0, 0, 0, 0, 255, 0]);
        rectangle(&mut reply, 1, 1, 0, &[0, 255, 0, 0]);
        rectangle(&mut reply, 0, 1, DESKTOP_SIZE, &[]);
        rectangle(&mut reply, 0, 1, 0, &[12, 34, 56, 0]);

        let mut viewer = Viewer::connect(trusted(reply), None).unwrap();
        assert_eq!(viewer.name(), "VM1");
        assert_eq!(
            viewer.next_frame().unwrap().rgba,
            [255, 0, 0, 255, 0, 0, 255, 255]
        );
        assert_eq!(
            viewer.next_frame().unwrap().rgba,
            [255, 0, 0, 255, 0, 255, 0, 255]
        );
        assert_eq!(viewer.next_frame().unwrap().width, 1);

        let request_offset = viewer.channel.request.len();
        assert_eq!(viewer.next_frame().unwrap().rgba, [12, 34, 56, 255]);
        assert_eq!(
            &viewer.channel.request[request_offset..],
            &[3, 0, 0, 0, 0, 0, 0, 1, 0, 1]
        );

        viewer.key(0x61, true).unwrap();
        viewer.pointer(9, 4, 1).unwrap();
        viewer.release_input().unwrap();
        assert!(viewer
            .channel
            .request
            .ends_with(&[4, 0, 0, 0, 0, 0, 0, 0x61, 5, 0, 0, 0, 0, 0]));
    }

    #[test]
    fn does_not_accept_weaker_rfb_auth_or_out_of_bounds_rectangles() {
        let expected_password = Viewer::connect(trusted(fixture()), Some(b"password"));
        assert!(expected_password.is_err());

        let mut reply = fixture();
        rectangle(&mut reply, 2, 1, 0, &[]);
        let mut viewer = Viewer::connect(trusted(reply), None).unwrap();
        assert!(viewer.next_frame().is_err());
    }
}
