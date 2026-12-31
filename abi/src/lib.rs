//! libonii-windowcast: Windowcast's device identity, trust store and PIN
//! pairing behind one C interface, so every app on a device links one
//! installed copy instead of compiling its own (mytop-project/tracker#1035,
//! section 7; the owner, 2026-12-31: "I definitely wanna do dynamic linking
//! from now on" and "One C interface").
//!
//! `onii-windowcast.h` is the interface and its spec. The rules:
//! - Every function starts with `onii_wc_`.
//! - Objects are opaque pointers made by a `_new`/`_generate`/`_load` call
//!   and freed by their `_free` call; a null pointer is always accepted by
//!   `_free`.
//! - Functions that can fail return an `int32_t`: [`ONII_WC_OK`] (0) or a
//!   negative `ONII_WC_ERR_*` code. Functions that write variable-length
//!   output take a buffer and its capacity, and return the length needed
//!   (or a negative code); with too small a buffer they write nothing.
//! - Keys and identities are raw bytes: a peer id is 32 bytes, a signature
//!   64, a nonce 32, a seed 32.
//! - A release only adds functions at the end. Removing or changing one is
//!   a breaking release with a new soname (oniidroid-platforms' library
//!   spec check holds `onii-windowcast.symbols` to that).

use std::ffi::{c_char, CStr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

use windowcast_identity::{Identity, PeerId, TrustStore};
use windowcast_pairing::{exchange, PairingStart, SessionKey};

/// Success.
pub const ONII_WC_OK: i32 = 0;
/// A required pointer was null, or a string was not UTF-8.
pub const ONII_WC_ERR_ARGUMENT: i32 = -1;
/// Reading or writing a file failed.
pub const ONII_WC_ERR_IO: i32 = -2;
/// A file or value is not what it should be (a corrupt identity file, a
/// peer id that is not 64 hex digits).
pub const ONII_WC_ERR_INVALID: i32 = -3;
/// The PIN exchange failed: a malformed or tampered message.
pub const ONII_WC_ERR_KEY_EXCHANGE: i32 = -4;
/// A PIN-derived tag did not match: a wrong PIN, or someone in the middle.
pub const ONII_WC_ERR_TAG: i32 = -5;
/// A signature is not the signer's.
pub const ONII_WC_ERR_SIGNATURE: i32 = -6;
/// The library panicked; the call had no effect.
pub const ONII_WC_ERR_INTERNAL: i32 = -7;

/// A device's persistent Ed25519 identity.
pub struct OniiWcIdentity(Identity);
/// A list of pinned peers.
pub struct OniiWcTrust(TrustStore);
/// One side of a PIN exchange in progress.
pub struct OniiWcPairing(PairingStart);
/// The key a finished PIN exchange derived.
pub struct OniiWcSessionKey(SessionKey);

/// One side's hello in the authenticated exchange (`windowcast_pairing::exchange::Hello`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OniiWcHello {
    /// The sender's identity.
    pub peer: [u8; 32],
    /// Fresh for every exchange.
    pub nonce: [u8; 32],
    /// What the client asks for, as the caller defines it; the host echoes it.
    pub mode: u8,
}

impl From<&OniiWcHello> for exchange::Hello {
    fn from(h: &OniiWcHello) -> Self {
        exchange::Hello {
            peer: PeerId(h.peer),
            nonce: h.nonce,
            mode: h.mode,
        }
    }
}

fn guard(f: impl FnOnce() -> i32) -> i32 {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(ONII_WC_ERR_INTERNAL)
}

fn guard_len(f: impl FnOnce() -> i64) -> i64 {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(i64::from(ONII_WC_ERR_INTERNAL))
}

unsafe fn path<'a>(p: *const c_char) -> Option<&'a Path> {
    if p.is_null() {
        return None;
    }
    CStr::from_ptr(p).to_str().ok().map(Path::new)
}

unsafe fn bytes<'a>(p: *const u8, len: usize) -> Option<&'a [u8]> {
    if len == 0 {
        return Some(&[]);
    }
    (!p.is_null()).then(|| std::slice::from_raw_parts(p, len))
}

unsafe fn array<const N: usize>(p: *const u8) -> Option<[u8; N]> {
    (!p.is_null()).then(|| {
        let mut out = [0u8; N];
        out.copy_from_slice(std::slice::from_raw_parts(p, N));
        out
    })
}

unsafe fn write(out: *mut u8, data: &[u8]) {
    std::ptr::copy_nonoverlapping(data.as_ptr(), out, data.len());
}

/// Writes `data` into `out` when it fits in `cap`; returns its length.
unsafe fn write_sized(out: *mut u8, cap: usize, data: &[u8]) -> i64 {
    if !out.is_null() && data.len() <= cap {
        write(out, data);
    }
    data.len() as i64
}

fn identity_error(e: windowcast_identity::IdentityError) -> i32 {
    match e {
        windowcast_identity::IdentityError::Io(_) => ONII_WC_ERR_IO,
        windowcast_identity::IdentityError::Corrupt => ONII_WC_ERR_INVALID,
    }
}

fn pairing_error(e: windowcast_pairing::PairingError) -> i32 {
    match e {
        windowcast_pairing::PairingError::KeyExchangeFailed => ONII_WC_ERR_KEY_EXCHANGE,
        windowcast_pairing::PairingError::FingerprintAuthFailed => ONII_WC_ERR_TAG,
        windowcast_pairing::PairingError::SignatureFailed => ONII_WC_ERR_SIGNATURE,
    }
}

// --- The library ----------------------------------------------------------------------------------------

/// The library's version as `major << 16 | minor << 8 | patch`, so an app can
/// check at start that the installed library is new enough for what it calls.
#[no_mangle]
pub extern "C" fn onii_wc_version() -> u32 {
    let mut parts = env!("CARGO_PKG_VERSION")
        .split('.')
        .map(|p| p.parse::<u32>().unwrap_or(0));
    let (major, minor, patch) = (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    );
    (major << 16) | (minor << 8) | patch
}

// --- Identity -------------------------------------------------------------------------------------------

/// A new random identity. Free it with [`onii_wc_identity_free`].
#[no_mangle]
pub extern "C" fn onii_wc_identity_generate() -> *mut OniiWcIdentity {
    catch_unwind(|| Box::into_raw(Box::new(OniiWcIdentity(Identity::generate()))))
        .unwrap_or(std::ptr::null_mut())
}

/// The identity in the file at `path`, or a new one written there when there
/// is none (its folder must exist).
///
/// # Safety
/// `path` is a NUL-terminated UTF-8 string; `out` is valid for one pointer.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_identity_load_or_generate(
    path: *const c_char,
    out: *mut *mut OniiWcIdentity,
) -> i32 {
    guard(|| {
        let (Some(path), false) = (self::path(path), out.is_null()) else {
            return ONII_WC_ERR_ARGUMENT;
        };
        match Identity::load_or_generate(path) {
            Ok(identity) => {
                *out = Box::into_raw(Box::new(OniiWcIdentity(identity)));
                ONII_WC_OK
            }
            Err(e) => identity_error(e),
        }
    })
}

/// The identity from its 32-byte seed (the identity file's content).
///
/// # Safety
/// `seed` is valid for 32 bytes.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_identity_from_seed(seed: *const u8) -> *mut OniiWcIdentity {
    match array::<32>(seed) {
        Some(seed) => Box::into_raw(Box::new(OniiWcIdentity(Identity::from_seed(&seed)))),
        None => std::ptr::null_mut(),
    }
}

/// Frees an identity.
///
/// # Safety
/// `identity` came from this library and is not used again; null is fine.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_identity_free(identity: *mut OniiWcIdentity) {
    if !identity.is_null() {
        drop(Box::from_raw(identity));
    }
}

/// Writes the identity's 32-byte peer id (its public key) into `out`.
///
/// # Safety
/// `identity` is valid; `out` is valid for 32 bytes.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_identity_peer_id(
    identity: *const OniiWcIdentity,
    out: *mut u8,
) -> i32 {
    match (identity.as_ref(), out.is_null()) {
        (Some(identity), false) => {
            write(out, &identity.0.peer_id().0);
            ONII_WC_OK
        }
        _ => ONII_WC_ERR_ARGUMENT,
    }
}

/// Signs `message` with the identity: 64 bytes into `out`.
///
/// # Safety
/// `identity` is valid; `message` is valid for `len` bytes; `out` for 64.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_identity_sign(
    identity: *const OniiWcIdentity,
    message: *const u8,
    len: usize,
    out: *mut u8,
) -> i32 {
    guard(
        || match (identity.as_ref(), bytes(message, len), out.is_null()) {
            (Some(identity), Some(message), false) => {
                write(out, &identity.0.sign(message).to_bytes());
                ONII_WC_OK
            }
            _ => ONII_WC_ERR_ARGUMENT,
        },
    )
}

/// The raw 64-byte Ed25519 keypair (seed, then public key), for libraries that
/// take a raw key. Treat it as the secret it is.
///
/// # Safety
/// `identity` is valid; `out` is valid for 64 bytes.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_identity_keypair(
    identity: *const OniiWcIdentity,
    out: *mut u8,
) -> i32 {
    match (identity.as_ref(), out.is_null()) {
        (Some(identity), false) => {
            write(out, &identity.0.to_keypair_bytes());
            ONII_WC_OK
        }
        _ => ONII_WC_ERR_ARGUMENT,
    }
}

/// Whether `signature` (`signature_len` bytes; anything but 64 fails) is the
/// signature of `peer` over `message`. Returns 1 or 0.
///
/// # Safety
/// `peer` is valid for 32 bytes, `message` for `len`, `signature` for
/// `signature_len`.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_verify(
    peer: *const u8,
    message: *const u8,
    len: usize,
    signature: *const u8,
    signature_len: usize,
) -> i32 {
    guard(|| {
        match (
            array::<32>(peer),
            bytes(message, len),
            bytes(signature, signature_len),
        ) {
            (Some(peer), Some(message), Some(signature)) => i32::from(
                windowcast_identity::verify_bytes(&PeerId(peer), message, signature),
            ),
            _ => 0,
        }
    })
}

/// Writes a peer id as 64 lowercase hex digits and a NUL into `out`.
///
/// # Safety
/// `peer` is valid for 32 bytes; `out` for 65.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_peer_id_to_hex(peer: *const u8, out: *mut c_char) -> i32 {
    match (array::<32>(peer), out.is_null()) {
        (Some(peer), false) => {
            let hex = PeerId(peer).to_hex();
            write(out.cast(), hex.as_bytes());
            *out.add(hex.len()) = 0;
            ONII_WC_OK
        }
        _ => ONII_WC_ERR_ARGUMENT,
    }
}

/// Reads a peer id from 64 hex digits into `out` (32 bytes).
///
/// # Safety
/// `hex` is a NUL-terminated string; `out` is valid for 32 bytes.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_peer_id_from_hex(hex: *const c_char, out: *mut u8) -> i32 {
    if hex.is_null() || out.is_null() {
        return ONII_WC_ERR_ARGUMENT;
    }
    let Ok(hex) = CStr::from_ptr(hex).to_str() else {
        return ONII_WC_ERR_ARGUMENT;
    };
    match PeerId::from_hex(hex) {
        Ok(peer) => {
            write(out, &peer.0);
            ONII_WC_OK
        }
        Err(_) => ONII_WC_ERR_INVALID,
    }
}

/// The folder this computer's Windowcast host keeps its identity and trusted
/// clients in, shared by every program that hosts (`windowcast_identity::computer_dir`).
/// Writes it, NUL-terminated, into `out` when it fits in `cap` bytes; returns
/// its length without the NUL.
///
/// # Safety
/// `out` is valid for `cap` bytes, or null to ask the length.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_computer_dir(out: *mut c_char, cap: usize) -> i64 {
    guard_len(|| {
        let dir = windowcast_identity::computer_dir();
        let text = dir.to_string_lossy();
        let n = text.len();
        if !out.is_null() && n < cap {
            write(out.cast(), text.as_bytes());
            *out.add(n) = 0;
        }
        n as i64
    })
}

// --- Trust store ----------------------------------------------------------------------------------------

/// An empty trust store.
#[no_mangle]
pub extern "C" fn onii_wc_trust_new() -> *mut OniiWcTrust {
    Box::into_raw(Box::new(OniiWcTrust(TrustStore::default())))
}

/// The trust store in the file at `path` (empty when there is none).
///
/// # Safety
/// `path` is a NUL-terminated UTF-8 string; `out` is valid for one pointer.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_trust_load(
    path: *const c_char,
    out: *mut *mut OniiWcTrust,
) -> i32 {
    guard(|| {
        let (Some(path), false) = (self::path(path), out.is_null()) else {
            return ONII_WC_ERR_ARGUMENT;
        };
        match TrustStore::load(path) {
            Ok(store) => {
                *out = Box::into_raw(Box::new(OniiWcTrust(store)));
                ONII_WC_OK
            }
            Err(e) => identity_error(e),
        }
    })
}

/// Saves the trust store to `path`, replacing the file in one step.
///
/// # Safety
/// `trust` is valid; `path` is a NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_trust_save(trust: *const OniiWcTrust, path: *const c_char) -> i32 {
    guard(|| match (trust.as_ref(), self::path(path)) {
        (Some(trust), Some(path)) => match trust.0.save(path) {
            Ok(()) => ONII_WC_OK,
            Err(e) => identity_error(e),
        },
        _ => ONII_WC_ERR_ARGUMENT,
    })
}

/// Frees a trust store.
///
/// # Safety
/// `trust` came from this library and is not used again; null is fine.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_trust_free(trust: *mut OniiWcTrust) {
    if !trust.is_null() {
        drop(Box::from_raw(trust));
    }
}

/// Pins `peer` (32 bytes).
///
/// # Safety
/// `trust` is valid; `peer` is valid for 32 bytes.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_trust_pin(trust: *mut OniiWcTrust, peer: *const u8) -> i32 {
    match (trust.as_mut(), array::<32>(peer)) {
        (Some(trust), Some(peer)) => {
            trust.0.pin(PeerId(peer));
            ONII_WC_OK
        }
        _ => ONII_WC_ERR_ARGUMENT,
    }
}

/// Stops trusting `peer` (32 bytes).
///
/// # Safety
/// `trust` is valid; `peer` is valid for 32 bytes.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_trust_revoke(trust: *mut OniiWcTrust, peer: *const u8) -> i32 {
    match (trust.as_mut(), array::<32>(peer)) {
        (Some(trust), Some(peer)) => {
            trust.0.revoke(&PeerId(peer));
            ONII_WC_OK
        }
        _ => ONII_WC_ERR_ARGUMENT,
    }
}

/// Whether `peer` (32 bytes) is pinned: 1 or 0.
///
/// # Safety
/// `trust` is valid; `peer` is valid for 32 bytes.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_trust_is_pinned(
    trust: *const OniiWcTrust,
    peer: *const u8,
) -> i32 {
    match (trust.as_ref(), array::<32>(peer)) {
        (Some(trust), Some(peer)) => i32::from(trust.0.is_pinned(&PeerId(peer))),
        _ => 0,
    }
}

/// Writes every pinned peer, 32 bytes each, into `out` when they fit in `cap`
/// bytes; returns the bytes needed (32 times the number of peers).
///
/// # Safety
/// `trust` is valid; `out` is valid for `cap` bytes, or null to ask the size.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_trust_peers(
    trust: *const OniiWcTrust,
    out: *mut u8,
    cap: usize,
) -> i64 {
    let Some(trust) = trust.as_ref() else {
        return i64::from(ONII_WC_ERR_ARGUMENT);
    };
    let mut all: Vec<u8> = Vec::new();
    for peer in trust.0.peers() {
        all.extend_from_slice(&peer.0);
    }
    write_sized(out, cap, &all)
}

/// Pins (`pin` non-zero) or revokes `peer` in the trust store file at `path`,
/// as that file is now, and saves it, so two programs sharing one file keep
/// each other's changes (`TrustStore::update`).
///
/// # Safety
/// `path` is a NUL-terminated UTF-8 string; `peer` is valid for 32 bytes.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_trust_update(
    path: *const c_char,
    peer: *const u8,
    pin: i32,
) -> i32 {
    guard(|| {
        let (Some(path), Some(peer)) = (self::path(path), array::<32>(peer)) else {
            return ONII_WC_ERR_ARGUMENT;
        };
        let peer = PeerId(peer);
        match TrustStore::update(path, |store| {
            if pin != 0 {
                store.pin(peer)
            } else {
                store.revoke(&peer)
            }
        }) {
            Ok(_) => ONII_WC_OK,
            Err(e) => identity_error(e),
        }
    })
}

// --- PIN pairing ----------------------------------------------------------------------------------------

/// The client side of a PIN exchange (the side whose person types the PIN).
pub const ONII_WC_ROLE_CLIENT: i32 = 0;
/// The host side (the side that shows the PIN).
pub const ONII_WC_ROLE_HOST: i32 = 1;

/// Writes a fresh 6-digit PIN and a NUL into `out`.
///
/// # Safety
/// `out` is valid for 7 bytes.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_generate_pin(out: *mut c_char) -> i32 {
    if out.is_null() {
        return ONII_WC_ERR_ARGUMENT;
    }
    let pin = windowcast_pairing::generate_pin();
    write(out.cast(), pin.as_bytes());
    *out.add(pin.len()) = 0;
    ONII_WC_OK
}

/// Starts one side of a PIN exchange. Send [`onii_wc_pairing_message`] to the
/// other side, then [`onii_wc_pairing_finish`] with its message.
///
/// # Safety
/// `pin` is a NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_pairing_start(
    role: i32,
    pin: *const c_char,
) -> *mut OniiWcPairing {
    if pin.is_null() {
        return std::ptr::null_mut();
    }
    let Ok(pin) = CStr::from_ptr(pin).to_str() else {
        return std::ptr::null_mut();
    };
    let start = match role {
        ONII_WC_ROLE_CLIENT => windowcast_pairing::start_client(pin),
        ONII_WC_ROLE_HOST => windowcast_pairing::start_host(pin),
        _ => return std::ptr::null_mut(),
    };
    Box::into_raw(Box::new(OniiWcPairing(start)))
}

/// The message this side sends: written into `out` when it fits in `cap`;
/// returns its length.
///
/// # Safety
/// `pairing` is valid; `out` is valid for `cap` bytes, or null to ask the length.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_pairing_message(
    pairing: *const OniiWcPairing,
    out: *mut u8,
    cap: usize,
) -> i64 {
    match pairing.as_ref() {
        Some(pairing) => write_sized(out, cap, &pairing.0.outbound_message),
        None => i64::from(ONII_WC_ERR_ARGUMENT),
    }
}

/// Finishes the exchange with the other side's message, which consumes
/// `pairing` (do not free it afterwards, whatever this returns). On success
/// `*key` is the derived key; a wrong PIN is only found when a tag made with
/// it fails to check ([`onii_wc_check`], [`onii_wc_verify_tag`]).
///
/// # Safety
/// `pairing` came from [`onii_wc_pairing_start`]; `message` is valid for `len`
/// bytes; `key` is valid for one pointer.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_pairing_finish(
    pairing: *mut OniiWcPairing,
    message: *const u8,
    len: usize,
    key: *mut *mut OniiWcSessionKey,
) -> i32 {
    if pairing.is_null() {
        return ONII_WC_ERR_ARGUMENT;
    }
    let pairing = Box::from_raw(pairing);
    guard(|| {
        let (Some(message), false) = (bytes(message, len), key.is_null()) else {
            return ONII_WC_ERR_ARGUMENT;
        };
        match windowcast_pairing::finish(pairing.0, message) {
            Ok(k) => {
                *key = Box::into_raw(Box::new(OniiWcSessionKey(k)));
                ONII_WC_OK
            }
            Err(e) => pairing_error(e),
        }
    })
}

/// Frees an exchange that was never finished.
///
/// # Safety
/// `pairing` came from this library and is not used again; null is fine.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_pairing_free(pairing: *mut OniiWcPairing) {
    if !pairing.is_null() {
        drop(Box::from_raw(pairing));
    }
}

/// Frees a session key, wiping it.
///
/// # Safety
/// `key` came from this library and is not used again; null is fine.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_session_key_free(key: *mut OniiWcSessionKey) {
    if !key.is_null() {
        drop(Box::from_raw(key));
    }
}

/// The key's 32-byte tag over `data` (`windowcast_pairing::authenticate_fingerprint`).
///
/// # Safety
/// `key` is valid; `data` is valid for `len` bytes; `out` for 32.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_tag(
    key: *const OniiWcSessionKey,
    data: *const u8,
    len: usize,
    out: *mut u8,
) -> i32 {
    match (key.as_ref(), bytes(data, len), out.is_null()) {
        (Some(key), Some(data), false) => {
            write(
                out,
                &windowcast_pairing::authenticate_fingerprint(&key.0, data),
            );
            ONII_WC_OK
        }
        _ => ONII_WC_ERR_ARGUMENT,
    }
}

/// Checks a 32-byte tag over `data`: [`ONII_WC_OK`] or [`ONII_WC_ERR_TAG`].
///
/// # Safety
/// `key` is valid; `data` is valid for `len` bytes; `tag` for 32.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_verify_tag(
    key: *const OniiWcSessionKey,
    data: *const u8,
    len: usize,
    tag: *const u8,
) -> i32 {
    match (key.as_ref(), bytes(data, len), array::<32>(tag)) {
        (Some(key), Some(data), Some(tag)) => {
            match windowcast_pairing::verify_fingerprint(&key.0, data, &tag) {
                Ok(()) => ONII_WC_OK,
                Err(e) => pairing_error(e),
            }
        }
        _ => ONII_WC_ERR_ARGUMENT,
    }
}

// --- The authenticated exchange -------------------------------------------------------------------------

/// Writes 32 fresh random bytes into `out`, for a hello's nonce.
///
/// # Safety
/// `out` is valid for 32 bytes.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_fresh_nonce(out: *mut u8) -> i32 {
    if out.is_null() {
        return ONII_WC_ERR_ARGUMENT;
    }
    write(out, &exchange::fresh_nonce());
    ONII_WC_OK
}

/// What a description's proof covers (`windowcast_pairing::exchange::transcript`):
/// written into `out` when it fits in `cap`; returns its length.
///
/// # Safety
/// `label` is valid for `label_len` bytes, `client` and `host` are valid,
/// `binding` for 32 bytes, `description` for `description_len`, `out` for
/// `cap` (or null to ask the length).
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn onii_wc_transcript(
    label: *const u8,
    label_len: usize,
    kind: u8,
    client: *const OniiWcHello,
    host: *const OniiWcHello,
    binding: *const u8,
    description: *const u8,
    description_len: usize,
    out: *mut u8,
    cap: usize,
) -> i64 {
    guard_len(|| {
        match (
            bytes(label, label_len),
            client.as_ref(),
            host.as_ref(),
            array::<32>(binding),
            bytes(description, description_len),
        ) {
            (Some(label), Some(client), Some(host), Some(binding), Some(description)) => {
                let t = exchange::transcript(
                    label,
                    kind,
                    &client.into(),
                    &host.into(),
                    &binding,
                    description,
                );
                write_sized(out, cap, &t)
            }
            _ => i64::from(ONII_WC_ERR_ARGUMENT),
        }
    })
}

/// Proves a transcript: the identity's 64-byte signature into `signature`
/// and, while pairing (`key` not null), the key's 32-byte tag into `tag`.
///
/// # Safety
/// `identity` is valid, `key` valid or null, `transcript` valid for `len`
/// bytes, `signature` for 64, `tag` for 32 when `key` is not null.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_prove(
    identity: *const OniiWcIdentity,
    key: *const OniiWcSessionKey,
    transcript: *const u8,
    len: usize,
    signature: *mut u8,
    tag: *mut u8,
) -> i32 {
    guard(|| {
        let (Some(identity), Some(t), false) = (
            identity.as_ref(),
            bytes(transcript, len),
            signature.is_null(),
        ) else {
            return ONII_WC_ERR_ARGUMENT;
        };
        let key = key.as_ref().map(|k| &k.0);
        if key.is_some() && tag.is_null() {
            return ONII_WC_ERR_ARGUMENT;
        }
        let proof = exchange::prove(&identity.0, key, t);
        write(signature, &proof.signature);
        if let Some(pin_tag) = proof.pin_tag {
            write(tag, &pin_tag);
        }
        ONII_WC_OK
    })
}

/// Checks a proof from `signer` (32 bytes): its signature always and, while
/// pairing (`key` not null), its tag, which must then be given.
/// [`ONII_WC_OK`], [`ONII_WC_ERR_TAG`] or [`ONII_WC_ERR_SIGNATURE`].
///
/// # Safety
/// `signer` is valid for 32 bytes, `key` valid or null, `transcript` for
/// `len` bytes, `signature` for `signature_len`, `tag` for 32 or null.
#[no_mangle]
pub unsafe extern "C" fn onii_wc_check(
    signer: *const u8,
    key: *const OniiWcSessionKey,
    transcript: *const u8,
    len: usize,
    signature: *const u8,
    signature_len: usize,
    tag: *const u8,
) -> i32 {
    guard(|| {
        let (Some(signer), Some(t), Some(signature)) = (
            array::<32>(signer),
            bytes(transcript, len),
            bytes(signature, signature_len),
        ) else {
            return ONII_WC_ERR_ARGUMENT;
        };
        let proof = exchange::Proof {
            signature: signature.to_vec(),
            pin_tag: array::<32>(tag),
        };
        match exchange::check(&PeerId(signer), key.as_ref().map(|k| &k.0), t, &proof) {
            Ok(()) => ONII_WC_OK,
            Err(e) => pairing_error(e),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_exchange_and_proofs_check_through_the_c_interface() {
        unsafe {
            let (client, host) = (onii_wc_identity_generate(), onii_wc_identity_generate());
            let pin = c"482913".as_ptr();
            let (c, h) = (
                onii_wc_pairing_start(ONII_WC_ROLE_CLIENT, pin),
                onii_wc_pairing_start(ONII_WC_ROLE_HOST, pin),
            );
            let mut cm = vec![0u8; onii_wc_pairing_message(c, std::ptr::null_mut(), 0) as usize];
            let mut hm = vec![0u8; onii_wc_pairing_message(h, std::ptr::null_mut(), 0) as usize];
            onii_wc_pairing_message(c, cm.as_mut_ptr(), cm.len());
            onii_wc_pairing_message(h, hm.as_mut_ptr(), hm.len());
            let (mut ck, mut hk) = (std::ptr::null_mut(), std::ptr::null_mut());
            assert_eq!(
                onii_wc_pairing_finish(c, hm.as_ptr(), hm.len(), &mut ck),
                ONII_WC_OK
            );
            assert_eq!(
                onii_wc_pairing_finish(h, cm.as_ptr(), cm.len(), &mut hk),
                ONII_WC_OK
            );

            let hello = |identity: *const OniiWcIdentity| {
                let mut out = OniiWcHello {
                    peer: [0; 32],
                    nonce: [0; 32],
                    mode: 0,
                };
                onii_wc_identity_peer_id(identity, out.peer.as_mut_ptr());
                onii_wc_fresh_nonce(out.nonce.as_mut_ptr());
                out
            };
            let (ch, hh) = (hello(client), hello(host));
            // Five bytes, the trailing nul included, as before.
            const LABEL: &[u8] = b"test\0";
            let binding = [0u8; 32];
            let desc = b"v=0";
            let n = onii_wc_transcript(
                LABEL.as_ptr(),
                LABEL.len(),
                0,
                &ch,
                &hh,
                binding.as_ptr(),
                desc.as_ptr(),
                desc.len(),
                std::ptr::null_mut(),
                0,
            );
            let mut t = vec![0u8; n as usize];
            onii_wc_transcript(
                LABEL.as_ptr(),
                LABEL.len(),
                0,
                &ch,
                &hh,
                binding.as_ptr(),
                desc.as_ptr(),
                desc.len(),
                t.as_mut_ptr(),
                t.len(),
            );
            let (mut sig, mut tag) = ([0u8; 64], [0u8; 32]);
            assert_eq!(
                onii_wc_prove(
                    client,
                    ck,
                    t.as_ptr(),
                    t.len(),
                    sig.as_mut_ptr(),
                    tag.as_mut_ptr()
                ),
                ONII_WC_OK
            );
            assert_eq!(
                onii_wc_check(
                    ch.peer.as_ptr(),
                    hk,
                    t.as_ptr(),
                    t.len(),
                    sig.as_ptr(),
                    64,
                    tag.as_ptr()
                ),
                ONII_WC_OK
            );
            // The other side's identity did not sign it.
            assert_eq!(
                onii_wc_check(
                    hh.peer.as_ptr(),
                    hk,
                    t.as_ptr(),
                    t.len(),
                    sig.as_ptr(),
                    64,
                    tag.as_ptr()
                ),
                ONII_WC_ERR_SIGNATURE
            );
            // A wrong PIN derives another key, whose tag fails.
            let wrong = onii_wc_pairing_start(ONII_WC_ROLE_HOST, c"000000".as_ptr());
            let mut wm =
                vec![0u8; onii_wc_pairing_message(wrong, std::ptr::null_mut(), 0) as usize];
            onii_wc_pairing_message(wrong, wm.as_mut_ptr(), wm.len());
            let mut wk = std::ptr::null_mut();
            let c2 = onii_wc_pairing_start(ONII_WC_ROLE_CLIENT, pin);
            let mut c2m = vec![0u8; onii_wc_pairing_message(c2, std::ptr::null_mut(), 0) as usize];
            onii_wc_pairing_message(c2, c2m.as_mut_ptr(), c2m.len());
            let mut c2k = std::ptr::null_mut();
            onii_wc_pairing_finish(c2, wm.as_ptr(), wm.len(), &mut c2k);
            onii_wc_pairing_finish(wrong, c2m.as_ptr(), c2m.len(), &mut wk);
            let mut t2 = [0u8; 32];
            onii_wc_tag(c2k, b"x".as_ptr(), 1, t2.as_mut_ptr());
            assert_eq!(
                onii_wc_verify_tag(wk, b"x".as_ptr(), 1, t2.as_ptr()),
                ONII_WC_ERR_TAG
            );

            for k in [ck, hk, wk, c2k] {
                onii_wc_session_key_free(k);
            }
            onii_wc_identity_free(client);
            onii_wc_identity_free(host);
        }
    }

    #[test]
    fn identities_trust_stores_and_hex_round_trip() {
        unsafe {
            let dir = std::env::temp_dir().join(format!("onii-wc-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let key = std::ffi::CString::new(dir.join("id.key").to_str().unwrap()).unwrap();
            let (mut a, mut b) = (std::ptr::null_mut(), std::ptr::null_mut());
            assert_eq!(
                onii_wc_identity_load_or_generate(key.as_ptr(), &mut a),
                ONII_WC_OK
            );
            assert_eq!(
                onii_wc_identity_load_or_generate(key.as_ptr(), &mut b),
                ONII_WC_OK
            );
            let (mut pa, mut pb) = ([0u8; 32], [0u8; 32]);
            onii_wc_identity_peer_id(a, pa.as_mut_ptr());
            onii_wc_identity_peer_id(b, pb.as_mut_ptr());
            assert_eq!(pa, pb, "the file's identity comes back");

            let mut hex = [0 as c_char; 65];
            onii_wc_peer_id_to_hex(pa.as_ptr(), hex.as_mut_ptr());
            let mut back = [0u8; 32];
            assert_eq!(
                onii_wc_peer_id_from_hex(hex.as_ptr(), back.as_mut_ptr()),
                ONII_WC_OK
            );
            assert_eq!(back, pa);
            assert_eq!(
                onii_wc_peer_id_from_hex(c"zz".as_ptr(), back.as_mut_ptr()),
                ONII_WC_ERR_INVALID
            );

            let mut sig = [0u8; 64];
            onii_wc_identity_sign(a, b"m".as_ptr(), 1, sig.as_mut_ptr());
            assert_eq!(
                onii_wc_verify(pa.as_ptr(), b"m".as_ptr(), 1, sig.as_ptr(), 64),
                1
            );
            assert_eq!(
                onii_wc_verify(pa.as_ptr(), b"n".as_ptr(), 1, sig.as_ptr(), 64),
                0
            );

            let trust_path = std::ffi::CString::new(dir.join("trusted").to_str().unwrap()).unwrap();
            assert_eq!(
                onii_wc_trust_update(trust_path.as_ptr(), pa.as_ptr(), 1),
                ONII_WC_OK
            );
            let mut t = std::ptr::null_mut();
            assert_eq!(onii_wc_trust_load(trust_path.as_ptr(), &mut t), ONII_WC_OK);
            assert_eq!(onii_wc_trust_is_pinned(t, pa.as_ptr()), 1);
            assert_eq!(onii_wc_trust_peers(t, std::ptr::null_mut(), 0), 32);
            onii_wc_trust_revoke(t, pa.as_ptr());
            assert_eq!(onii_wc_trust_is_pinned(t, pa.as_ptr()), 0);
            onii_wc_trust_free(t);
            onii_wc_identity_free(a);
            onii_wc_identity_free(b);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn the_version_is_the_packages() {
        assert_eq!(
            onii_wc_version() >> 16,
            env!("CARGO_PKG_VERSION_MAJOR").parse::<u32>().unwrap()
        );
        assert_eq!(
            (onii_wc_version() >> 8) & 0xff,
            env!("CARGO_PKG_VERSION_MINOR").parse::<u32>().unwrap()
        );
    }
}
