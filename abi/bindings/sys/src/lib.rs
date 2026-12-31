//! Raw bindings to libonii-windowcast's C interface, matching abi/onii-windowcast.h (the checked-in ABI spec,
//! mytop-project/tracker#1035, 7.2). Each function's contract is the header's comment for it; the safe
//! wrapper is onii-windowcast-rs. The abi workflow checks these names against abi/onii-windowcast.symbols.
#![no_std]
#![allow(non_camel_case_types)]

use core::ffi::c_char;

pub const ONII_WC_OK: i32 = 0;
pub const ONII_WC_ERR_ARGUMENT: i32 = -1;
pub const ONII_WC_ERR_IO: i32 = -2;
pub const ONII_WC_ERR_INVALID: i32 = -3;
pub const ONII_WC_ERR_KEY_EXCHANGE: i32 = -4;
pub const ONII_WC_ERR_TAG: i32 = -5;
pub const ONII_WC_ERR_SIGNATURE: i32 = -6;
pub const ONII_WC_ERR_INTERNAL: i32 = -7;
pub const ONII_WC_ROLE_CLIENT: i32 = 0;
pub const ONII_WC_ROLE_HOST: i32 = 1;

/// A device's persistent Ed25519 identity.
#[repr(C)]
pub struct OniiWcIdentity {
    _private: [u8; 0],
}

/// One side of a PIN exchange in progress.
#[repr(C)]
pub struct OniiWcPairing {
    _private: [u8; 0],
}

/// The key a finished PIN exchange derived.
#[repr(C)]
pub struct OniiWcSessionKey {
    _private: [u8; 0],
}

/// A list of pinned peers.
#[repr(C)]
pub struct OniiWcTrust {
    _private: [u8; 0],
}

/// One side's hello in the authenticated exchange.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OniiWcHello {
    pub peer: [u8; 32],
    pub nonce: [u8; 32],
    pub mode: u8,
}

extern "C" {
    pub fn onii_wc_version() -> u32;
    pub fn onii_wc_identity_generate() -> *mut OniiWcIdentity;
    pub fn onii_wc_identity_load_or_generate(
        path: *const c_char,
        out: *mut *mut OniiWcIdentity,
    ) -> i32;
    pub fn onii_wc_identity_from_seed(seed: *const u8) -> *mut OniiWcIdentity;
    pub fn onii_wc_identity_free(identity: *mut OniiWcIdentity);
    pub fn onii_wc_identity_peer_id(identity: *const OniiWcIdentity, out: *mut u8) -> i32;
    pub fn onii_wc_identity_sign(
        identity: *const OniiWcIdentity,
        message: *const u8,
        len: usize,
        out: *mut u8,
    ) -> i32;
    pub fn onii_wc_identity_keypair(identity: *const OniiWcIdentity, out: *mut u8) -> i32;
    pub fn onii_wc_verify(
        peer: *const u8,
        message: *const u8,
        len: usize,
        signature: *const u8,
        signature_len: usize,
    ) -> i32;
    pub fn onii_wc_peer_id_to_hex(peer: *const u8, out: *mut c_char) -> i32;
    pub fn onii_wc_peer_id_from_hex(hex: *const c_char, out: *mut u8) -> i32;
    pub fn onii_wc_computer_dir(out: *mut c_char, cap: usize) -> i64;
    pub fn onii_wc_trust_new() -> *mut OniiWcTrust;
    pub fn onii_wc_trust_load(path: *const c_char, out: *mut *mut OniiWcTrust) -> i32;
    pub fn onii_wc_trust_save(trust: *const OniiWcTrust, path: *const c_char) -> i32;
    pub fn onii_wc_trust_free(trust: *mut OniiWcTrust);
    pub fn onii_wc_trust_pin(trust: *mut OniiWcTrust, peer: *const u8) -> i32;
    pub fn onii_wc_trust_revoke(trust: *mut OniiWcTrust, peer: *const u8) -> i32;
    pub fn onii_wc_trust_is_pinned(trust: *const OniiWcTrust, peer: *const u8) -> i32;
    pub fn onii_wc_trust_peers(trust: *const OniiWcTrust, out: *mut u8, cap: usize) -> i64;
    pub fn onii_wc_trust_update(path: *const c_char, peer: *const u8, pin: i32) -> i32;
    pub fn onii_wc_generate_pin(out: *mut c_char) -> i32;
    pub fn onii_wc_pairing_start(role: i32, pin: *const c_char) -> *mut OniiWcPairing;
    pub fn onii_wc_pairing_message(pairing: *const OniiWcPairing, out: *mut u8, cap: usize) -> i64;
    pub fn onii_wc_pairing_finish(
        pairing: *mut OniiWcPairing,
        message: *const u8,
        len: usize,
        key: *mut *mut OniiWcSessionKey,
    ) -> i32;
    pub fn onii_wc_pairing_free(pairing: *mut OniiWcPairing);
    pub fn onii_wc_session_key_free(key: *mut OniiWcSessionKey);
    pub fn onii_wc_tag(
        key: *const OniiWcSessionKey,
        data: *const u8,
        len: usize,
        out: *mut u8,
    ) -> i32;
    pub fn onii_wc_verify_tag(
        key: *const OniiWcSessionKey,
        data: *const u8,
        len: usize,
        tag: *const u8,
    ) -> i32;
    pub fn onii_wc_fresh_nonce(out: *mut u8) -> i32;
    pub fn onii_wc_transcript(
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
    ) -> i64;
    pub fn onii_wc_prove(
        identity: *const OniiWcIdentity,
        key: *const OniiWcSessionKey,
        transcript: *const u8,
        len: usize,
        signature: *mut u8,
        tag: *mut u8,
    ) -> i32;
    pub fn onii_wc_check(
        signer: *const u8,
        key: *const OniiWcSessionKey,
        transcript: *const u8,
        len: usize,
        signature: *const u8,
        signature_len: usize,
        tag: *const u8,
    ) -> i32;
}
