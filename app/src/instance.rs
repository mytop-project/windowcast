//! One app per data folder. The running app takes requests on a loopback
//! port named in the data folder, with a random token, so only a process
//! that can read the folder can ask: another launch asks it to show its
//! window (and then ends), and `--open-pairing` asks it for a new PIN.

use std::io::{BufRead, Write};
use std::path::Path;
use std::time::Duration;

/// The file that says where the running app takes requests: its loopback
/// port and its token. The name is older than the app's single window,
/// when only the host took requests.
const IPC_FILE: &str = "host-ipc";

/// What another process can ask the running app for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// Show the window (another launch of the app).
    Show,
    /// Open pairing with a new PIN.
    OpenPairing,
    /// Only answer: is the app running? (A launch that starts in the tray.)
    Ping,
}

impl Request {
    fn verb(self) -> &'static str {
        match self {
            Request::Show => "show",
            Request::OpenPairing => "open-pairing",
            Request::Ping => "ping",
        }
    }
}

/// Asks the app running on `data_dir` for `request`; returns once it says
/// it has done it.
pub fn request(data_dir: &Path, request: Request) -> std::io::Result<()> {
    let invalid =
        |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, what.to_owned());
    let file = std::fs::read_to_string(data_dir.join(IPC_FILE)).map_err(|e| {
        std::io::Error::new(
            e.kind(),
            format!("no windowcast app is running on this data directory ({e})"),
        )
    })?;
    let (port, token) = file
        .trim()
        .split_once(' ')
        .ok_or_else(|| invalid("host-ipc is damaged"))?;
    let port: u16 = port.parse().map_err(|_| invalid("host-ipc is damaged"))?;
    let mut stream = std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_secs(3),
    )
    .map_err(|e| std::io::Error::new(e.kind(), format!("the app does not answer ({e})")))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    writeln!(stream, "{} {token}", request.verb())?;
    let mut answer = String::new();
    std::io::BufReader::new(stream).read_line(&mut answer)?;
    if answer.trim() == "ok" {
        Ok(())
    } else {
        Err(invalid("the app refused the request"))
    }
}

/// Takes requests for as long as the app runs, answering `ok` to each one
/// `handle` carries out. Blocks in `accept`, so a request is served the
/// moment it arrives.
pub fn serve(
    data_dir: &Path,
    handle: impl Fn(Request) -> bool + Send + 'static,
) -> std::io::Result<()> {
    use rand_core::{OsRng, RngCore};
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    let mut raw = [0u8; 16];
    OsRng.fill_bytes(&mut raw);
    let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let path = data_dir.join(IPC_FILE);
    std::fs::write(&path, format!("{} {token}", listener.local_addr()?.port()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut line = String::new();
            let Ok(reader) = stream.try_clone() else {
                continue;
            };
            // A request longer than a token and a verb is not ours.
            if std::io::BufReader::new(std::io::Read::take(reader, 128))
                .read_line(&mut line)
                .is_err()
            {
                continue;
            }
            let asked = [Request::Show, Request::OpenPairing, Request::Ping]
                .into_iter()
                .find(|request| line.trim() == format!("{} {token}", request.verb()));
            let mut stream = stream;
            if asked.is_some_and(&handle) {
                let _ = writeln!(stream, "ok");
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("wc-ipc-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn requests_reach_the_running_app() {
        let dir = folder("serve");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        serve(&dir, move |request| {
            log.lock().unwrap().push(request);
            request == Request::Show
        })
        .unwrap();
        request(&dir, Request::Show).unwrap();
        assert!(request(&dir, Request::OpenPairing).is_err());
        assert_eq!(*seen.lock().unwrap(), [Request::Show, Request::OpenPairing]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_token_is_needed() {
        let dir = folder("token");
        serve(&dir, |_| true).unwrap();
        let file = std::fs::read_to_string(dir.join(IPC_FILE)).unwrap();
        std::fs::write(
            dir.join(IPC_FILE),
            format!("{} wrong", file.split_once(' ').unwrap().0),
        )
        .unwrap();
        assert!(request(&dir, Request::Show).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn no_app_is_said_plainly() {
        let dir = folder("none");
        let e = request(&dir, Request::Show).unwrap_err();
        assert!(
            e.to_string().contains("no windowcast app is running"),
            "{e}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
