//! Windowcast's device identity, trust store and PIN pairing, called in the shared library libonii-windowcast
//! (mytop-project/tracker#1035, section 7) instead of compiled into each program. The names follow
//! windowcast-identity and windowcast-pairing so a program moves over by changing its imports.
//!
//! Call [`check_version`] once at start: it says whether the installed library is new enough for this
//! wrapper, so the program can tell the person to update instead of failing later.

use std::ffi::{CStr, CString};
use std::fmt;
use std::os::raw::c_char;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut, NonNull};

use onii_windowcast_sys as sys;

/// The oldest library this wrapper works with, as `major << 16 | minor << 8 | patch`.
pub const REQUIRED_VERSION: u32 = 0x00_29_00; // 0.41.0

/// What a call into the library returned instead of success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// A required value was missing or a string was not UTF-8 (or held a NUL).
    Argument,
    /// Reading or writing a file failed.
    Io,
    /// A file or value is not what it should be.
    Invalid,
    /// The PIN exchange failed: a malformed or tampered message.
    KeyExchange,
    /// A PIN-derived tag did not match: a wrong PIN, or someone in the middle.
    Tag,
    /// A signature is not the signer's.
    Signature,
    /// The library failed inside; the call had no effect.
    Internal,
    /// A code this wrapper doesn't know, from a newer library.
    Other(i32),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Argument => f.write_str("missing or malformed argument"),
            Error::Io => f.write_str("reading or writing a file failed"),
            Error::Invalid => f.write_str("the file or value is not valid"),
            Error::KeyExchange => f.write_str("the PIN exchange failed"),
            Error::Tag => f.write_str("the PIN did not match"),
            Error::Signature => f.write_str("the signature is not the signer's"),
            Error::Internal => f.write_str("the identity library failed"),
            Error::Other(code) => write!(f, "identity library error {code}"),
        }
    }
}

impl std::error::Error for Error {}

fn code(c: i32) -> Result<(), Error> {
    match c {
        sys::ONII_WC_OK => Ok(()),
        sys::ONII_WC_ERR_ARGUMENT => Err(Error::Argument),
        sys::ONII_WC_ERR_IO => Err(Error::Io),
        sys::ONII_WC_ERR_INVALID => Err(Error::Invalid),
        sys::ONII_WC_ERR_KEY_EXCHANGE => Err(Error::KeyExchange),
        sys::ONII_WC_ERR_TAG => Err(Error::Tag),
        sys::ONII_WC_ERR_SIGNATURE => Err(Error::Signature),
        sys::ONII_WC_ERR_INTERNAL => Err(Error::Internal),
        other => Err(Error::Other(other)),
    }
}

fn length(n: i64) -> Result<usize, Error> {
    if n < 0 {
        Err(code(n as i32).unwrap_err())
    } else {
        Ok(n as usize)
    }
}

/// Reads a variable-length result: asks the length, then fills a buffer of that size.
fn read_buffer(mut call: impl FnMut(*mut u8, usize) -> i64) -> Result<Vec<u8>, Error> {
    let n = length(call(null_mut(), 0))?;
    let mut out = vec![0u8; n];
    let m = length(call(out.as_mut_ptr(), out.len()))?;
    out.truncate(m);
    Ok(out)
}

fn c_path(path: &Path) -> Result<CString, Error> {
    let s = path.to_str().ok_or(Error::Argument)?;
    CString::new(s).map_err(|_| Error::Argument)
}

/// The installed library's version, as `(major, minor, patch)`.
pub fn library_version() -> (u8, u8, u8) {
    let v = unsafe { sys::onii_wc_version() };
    ((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// Whether the installed library is new enough for this wrapper. On `Err` it carries the installed version,
/// for a message like "needs the Onii Rainbow Windowcast library 0.41 or newer".
pub fn check_version() -> Result<(), (u8, u8, u8)> {
    let v = unsafe { sys::onii_wc_version() };
    if v >= REQUIRED_VERSION {
        Ok(())
    } else {
        Err(library_version())
    }
}

/// What to tell the person when the installed library is older than this program needs (tracker #1035,
/// 7.4), or `None` when it is new enough. `app` names the program, as the person knows it. Call it first
/// thing at start.
pub fn library_problem(app: &str) -> Option<String> {
    let (major, minor, patch) = check_version().err()?;
    let need = REQUIRED_VERSION;
    Some(format!(
        "{app} needs the Onii Rainbow Windowcast library {}.{} or newer, and this device has {major}.{minor}.{patch}. Update Onii Rainbow libraries.",
        (need >> 16) & 0xff,
        (need >> 8) & 0xff,
    ))
}

/// A device's public identity: its Ed25519 public key.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PeerId(pub [u8; 32]);

impl PeerId {
    /// 64 lowercase hex digits.
    pub fn to_hex(&self) -> String {
        let mut out = [0 as c_char; 65];
        let rc = unsafe { sys::onii_wc_peer_id_to_hex(self.0.as_ptr(), out.as_mut_ptr()) };
        debug_assert_eq!(rc, sys::ONII_WC_OK);
        unsafe { CStr::from_ptr(out.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    }

    /// Reads 64 hex digits.
    pub fn from_hex(hex: &str) -> Result<Self, Error> {
        let hex = CString::new(hex).map_err(|_| Error::Argument)?;
        let mut out = [0u8; 32];
        code(unsafe { sys::onii_wc_peer_id_from_hex(hex.as_ptr(), out.as_mut_ptr()) })?;
        Ok(PeerId(out))
    }

    /// Whether `signature` is this peer's signature over `message`.
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        unsafe {
            sys::onii_wc_verify(
                self.0.as_ptr(),
                message.as_ptr(),
                message.len(),
                signature.as_ptr(),
                signature.len(),
            ) == 1
        }
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PeerId({})", self.to_hex())
    }
}

/// A device's persistent Ed25519 identity, held by the library.
pub struct Identity(NonNull<sys::OniiWcIdentity>);

impl fmt::Debug for Identity {
    /// The public half only.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Identity({})", self.peer_id().to_hex())
    }
}

// The library's identity is an immutable key; its functions take it by const pointer.
unsafe impl Send for Identity {}
unsafe impl Sync for Identity {}

impl Identity {
    fn from_raw(p: *mut sys::OniiWcIdentity) -> Result<Self, Error> {
        NonNull::new(p).map(Identity).ok_or(Error::Internal)
    }

    /// A new random identity.
    pub fn generate() -> Self {
        Self::from_raw(unsafe { sys::onii_wc_identity_generate() })
            .expect("the library always returns a new identity")
    }

    /// The identity in the file at `path`, or a new one written there (its folder must exist).
    pub fn load_or_generate(path: &Path) -> Result<Self, Error> {
        let path = c_path(path)?;
        let mut out = null_mut();
        code(unsafe { sys::onii_wc_identity_load_or_generate(path.as_ptr(), &mut out) })?;
        Self::from_raw(out)
    }

    /// The identity from its 32-byte seed (the identity file's content).
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Self::from_raw(unsafe { sys::onii_wc_identity_from_seed(seed.as_ptr()) })
            .expect("any 32-byte seed is an identity")
    }

    /// The identity's public half.
    pub fn peer_id(&self) -> PeerId {
        let mut out = [0u8; 32];
        unsafe { sys::onii_wc_identity_peer_id(self.0.as_ptr(), out.as_mut_ptr()) };
        PeerId(out)
    }

    /// The identity's 64-byte signature over `message`.
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        let mut out = [0u8; 64];
        unsafe {
            sys::onii_wc_identity_sign(
                self.0.as_ptr(),
                message.as_ptr(),
                message.len(),
                out.as_mut_ptr(),
            )
        };
        out
    }

    /// The raw 64-byte keypair (seed, then public key), for libraries that take a raw key. A secret.
    pub fn keypair_bytes(&self) -> [u8; 64] {
        let mut out = [0u8; 64];
        unsafe { sys::onii_wc_identity_keypair(self.0.as_ptr(), out.as_mut_ptr()) };
        out
    }

    fn as_ptr(&self) -> *const sys::OniiWcIdentity {
        self.0.as_ptr()
    }
}

impl Drop for Identity {
    fn drop(&mut self) {
        unsafe { sys::onii_wc_identity_free(self.0.as_ptr()) }
    }
}

/// The folder this computer's Windowcast host keeps its identity and trusted clients in, shared by every
/// program that hosts.
pub fn computer_dir() -> PathBuf {
    // The returned length leaves out the NUL the library writes, so the buffer gets one byte more.
    let n = unsafe { sys::onii_wc_computer_dir(null_mut(), 0) };
    let Ok(n) = length(n) else {
        return PathBuf::new();
    };
    let mut out = vec![0u8; n + 1];
    let m = unsafe { sys::onii_wc_computer_dir(out.as_mut_ptr().cast(), out.len()) };
    match length(m) {
        Ok(m) if m <= n => {
            out.truncate(m);
            PathBuf::from(String::from_utf8_lossy(&out).into_owned())
        }
        _ => PathBuf::new(),
    }
}

/// The devices this one trusts.
pub struct TrustStore(NonNull<sys::OniiWcTrust>);

unsafe impl Send for TrustStore {}
// Only pin and revoke change the store, and they take `&mut self`; the rest only read it.
unsafe impl Sync for TrustStore {}

/// The file the computer's host keeps its identity in, inside [`computer_dir`] or a host's data folder.
pub const HOST_IDENTITY_FILE: &str = "agent-identity.key";
/// The file the computer's host keeps the clients it trusts in, beside [`HOST_IDENTITY_FILE`].
pub const HOST_TRUST_FILE: &str = "agent-trusted-clients";

impl TrustStore {
    /// An empty trust store.
    pub fn new() -> Self {
        TrustStore(
            NonNull::new(unsafe { sys::onii_wc_trust_new() })
                .expect("the library always returns a new store"),
        )
    }

    /// The trust store in the file at `path` (empty when there is none).
    pub fn load(path: &Path) -> Result<Self, Error> {
        let path = c_path(path)?;
        let mut out = null_mut();
        code(unsafe { sys::onii_wc_trust_load(path.as_ptr(), &mut out) })?;
        NonNull::new(out).map(TrustStore).ok_or(Error::Internal)
    }

    /// Saves the store to `path`, replacing the file in one step.
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        let path = c_path(path)?;
        code(unsafe { sys::onii_wc_trust_save(self.0.as_ptr(), path.as_ptr()) })
    }

    /// Trusts `peer` (given by value or by reference).
    pub fn pin(&mut self, peer: impl std::borrow::Borrow<PeerId>) {
        let peer = peer.borrow();
        unsafe { sys::onii_wc_trust_pin(self.0.as_ptr(), peer.0.as_ptr()) };
    }

    /// Stops trusting `peer`.
    pub fn revoke(&mut self, peer: &PeerId) {
        unsafe { sys::onii_wc_trust_revoke(self.0.as_ptr(), peer.0.as_ptr()) };
    }

    /// Whether `peer` is trusted.
    pub fn is_pinned(&self, peer: &PeerId) -> bool {
        unsafe { sys::onii_wc_trust_is_pinned(self.0.as_ptr(), peer.0.as_ptr()) == 1 }
    }

    /// Every trusted peer.
    pub fn peers(&self) -> Vec<PeerId> {
        let bytes =
            read_buffer(|out, cap| unsafe { sys::onii_wc_trust_peers(self.0.as_ptr(), out, cap) })
                .unwrap_or_default();
        bytes
            .as_chunks::<32>()
            .0
            .iter()
            .map(|c| PeerId(*c))
            .collect()
    }

    /// Pins (`pin` true) or revokes `peer` in the file at `path` as it is now, and saves it, so programs
    /// sharing one file keep each other's changes.
    pub fn update(path: &Path, peer: &PeerId, pin: bool) -> Result<(), Error> {
        let path = c_path(path)?;
        code(unsafe { sys::onii_wc_trust_update(path.as_ptr(), peer.0.as_ptr(), i32::from(pin)) })
    }
}

impl Default for TrustStore {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for TrustStore {
    fn clone(&self) -> Self {
        let mut copy = TrustStore::new();
        for peer in self.peers() {
            copy.pin(&peer);
        }
        copy
    }
}

impl fmt::Debug for TrustStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.peers()).finish()
    }
}

impl Drop for TrustStore {
    fn drop(&mut self) {
        unsafe { sys::onii_wc_trust_free(self.0.as_ptr()) }
    }
}

/// A fresh 6-digit PIN.
pub fn generate_pin() -> String {
    let mut out = [0 as c_char; 7];
    unsafe { sys::onii_wc_generate_pin(out.as_mut_ptr()) };
    unsafe { CStr::from_ptr(out.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

/// Which side of a PIN exchange this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The side whose person types the PIN.
    Client,
    /// The side that shows the PIN.
    Host,
}

/// One side of a PIN exchange in progress.
pub struct Pairing(NonNull<sys::OniiWcPairing>);

unsafe impl Send for Pairing {}

impl Pairing {
    /// Starts one side of the exchange with `pin`.
    pub fn start(role: Role, pin: &str) -> Result<Self, Error> {
        let pin = CString::new(pin).map_err(|_| Error::Argument)?;
        let role = match role {
            Role::Client => sys::ONII_WC_ROLE_CLIENT,
            Role::Host => sys::ONII_WC_ROLE_HOST,
        };
        NonNull::new(unsafe { sys::onii_wc_pairing_start(role, pin.as_ptr()) })
            .map(Pairing)
            .ok_or(Error::Argument)
    }

    /// The message this side sends to the other.
    pub fn message(&self) -> Vec<u8> {
        read_buffer(|out, cap| unsafe { sys::onii_wc_pairing_message(self.0.as_ptr(), out, cap) })
            .unwrap_or_default()
    }

    /// Finishes with the other side's message. A wrong PIN shows only when a tag made with the key fails.
    pub fn finish(self, message: &[u8]) -> Result<SessionKey, Error> {
        let raw = self.0.as_ptr();
        // The library consumes the pairing whatever happens.
        std::mem::forget(self);
        let mut key = null_mut();
        code(unsafe {
            sys::onii_wc_pairing_finish(raw, message.as_ptr(), message.len(), &mut key)
        })?;
        NonNull::new(key).map(SessionKey).ok_or(Error::Internal)
    }
}

impl Drop for Pairing {
    fn drop(&mut self) {
        unsafe { sys::onii_wc_pairing_free(self.0.as_ptr()) }
    }
}

/// The key a finished PIN exchange derived; wiped when dropped.
pub struct SessionKey(NonNull<sys::OniiWcSessionKey>);

impl fmt::Debug for SessionKey {
    /// Never the key itself.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionKey(..)")
    }
}

unsafe impl Send for SessionKey {}
unsafe impl Sync for SessionKey {}

impl SessionKey {
    /// The key's 32-byte tag over `data`.
    pub fn tag(&self, data: &[u8]) -> [u8; 32] {
        let mut out = [0u8; 32];
        unsafe { sys::onii_wc_tag(self.0.as_ptr(), data.as_ptr(), data.len(), out.as_mut_ptr()) };
        out
    }

    /// Checks a tag made with the same key.
    pub fn verify_tag(&self, data: &[u8], tag: &[u8; 32]) -> Result<(), Error> {
        code(unsafe {
            sys::onii_wc_verify_tag(self.0.as_ptr(), data.as_ptr(), data.len(), tag.as_ptr())
        })
    }

    fn as_ptr(&self) -> *const sys::OniiWcSessionKey {
        self.0.as_ptr()
    }
}

impl Drop for SessionKey {
    fn drop(&mut self) {
        unsafe { sys::onii_wc_session_key_free(self.0.as_ptr()) }
    }
}

/// The authenticated exchange both sides run after connecting (`windowcast_pairing::exchange`).
pub mod exchange {
    use super::*;

    /// One side's hello.
    pub type Hello = sys::OniiWcHello;

    /// A hello for `identity` with a fresh nonce.
    pub fn hello(identity: &Identity, mode: u8) -> Hello {
        Hello {
            peer: identity.peer_id().0,
            nonce: fresh_nonce(),
            mode,
        }
    }

    /// 32 fresh random bytes.
    pub fn fresh_nonce() -> [u8; 32] {
        let mut out = [0u8; 32];
        unsafe { sys::onii_wc_fresh_nonce(out.as_mut_ptr()) };
        out
    }

    /// What a description's proof covers.
    pub fn transcript(
        label: &[u8],
        kind: u8,
        client: &Hello,
        host: &Hello,
        binding: &[u8; 32],
        description: &[u8],
    ) -> Result<Vec<u8>, Error> {
        read_buffer(|out, cap| unsafe {
            sys::onii_wc_transcript(
                label.as_ptr(),
                label.len(),
                kind,
                client,
                host,
                binding.as_ptr(),
                description.as_ptr(),
                description.len(),
                out,
                cap,
            )
        })
    }

    /// A proof over a transcript: the identity's signature and, while pairing, the key's tag.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Proof {
        pub signature: [u8; 64],
        pub tag: Option<[u8; 32]>,
    }

    /// Proves `transcript` with `identity`, and with `key` while pairing.
    pub fn prove(
        identity: &Identity,
        key: Option<&SessionKey>,
        transcript: &[u8],
    ) -> Result<Proof, Error> {
        let mut signature = [0u8; 64];
        let mut tag = [0u8; 32];
        code(unsafe {
            sys::onii_wc_prove(
                identity.as_ptr(),
                key.map_or(null(), SessionKey::as_ptr),
                transcript.as_ptr(),
                transcript.len(),
                signature.as_mut_ptr(),
                tag.as_mut_ptr(),
            )
        })?;
        Ok(Proof {
            signature,
            tag: key.map(|_| tag),
        })
    }

    /// Checks a proof from `signer`: its signature always, and its tag while pairing (`key` given).
    pub fn check(
        signer: &PeerId,
        key: Option<&SessionKey>,
        transcript: &[u8],
        proof: &Proof,
    ) -> Result<(), Error> {
        code(unsafe {
            sys::onii_wc_check(
                signer.0.as_ptr(),
                key.map_or(null(), SessionKey::as_ptr),
                transcript.as_ptr(),
                transcript.len(),
                proof.signature.as_ptr(),
                proof.signature.len(),
                proof.tag.as_ref().map_or(null(), |t| t.as_ptr()),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_new_enough() {
        assert_eq!(check_version(), Ok(()));
    }

    #[test]
    fn identity_signs_and_round_trips() {
        let dir = std::env::temp_dir().join(format!("onii-wc-rs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("identity");
        let a = Identity::load_or_generate(&path).unwrap();
        let b = Identity::load_or_generate(&path).unwrap();
        assert_eq!(a.peer_id(), b.peer_id());
        let sig = a.sign(b"hello");
        assert!(a.peer_id().verify(b"hello", &sig));
        assert!(!a.peer_id().verify(b"other", &sig));
        let hex = a.peer_id().to_hex();
        assert_eq!(PeerId::from_hex(&hex).unwrap(), a.peer_id());
        let seed: [u8; 32] = a.keypair_bytes()[..32].try_into().unwrap();
        assert_eq!(Identity::from_seed(&seed).peer_id(), a.peer_id());

        let trust_path = dir.join("trust");
        let mut trust = TrustStore::load(&trust_path).unwrap();
        trust.pin(&b.peer_id());
        trust.save(&trust_path).unwrap();
        assert!(TrustStore::load(&trust_path)
            .unwrap()
            .is_pinned(&b.peer_id()));
        TrustStore::update(&trust_path, &b.peer_id(), false).unwrap();
        assert!(TrustStore::load(&trust_path).unwrap().peers().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pairing_with_the_same_pin_proves_and_a_wrong_pin_fails() {
        for (host_pin, ok) in [("123456", true), ("654321", false)] {
            let client = Pairing::start(Role::Client, "123456").unwrap();
            let host = Pairing::start(Role::Host, host_pin).unwrap();
            let (cm, hm) = (client.message(), host.message());
            let ck = client.finish(&hm).unwrap();
            let hk = host.finish(&cm).unwrap();

            let (ci, hi) = (Identity::generate(), Identity::generate());
            let (ch, hh) = (exchange::hello(&ci, 0), exchange::hello(&hi, 0));
            let t = exchange::transcript(b"test", 0, &ch, &hh, &[0u8; 32], b"v=0").unwrap();
            let proof = exchange::prove(&ci, Some(&ck), &t).unwrap();
            let result = exchange::check(&ci.peer_id(), Some(&hk), &t, &proof);
            assert_eq!(result.is_ok(), ok, "{result:?}");
        }
        assert_eq!(generate_pin().len(), 6);
        assert!(computer_dir().is_absolute() || computer_dir().as_os_str().is_empty());
    }
}
