# Security & authentication model

The naive version of "stream a window over WebRTC" — PIN just confirms a
human is present, WebRTC's DTLS handles the rest — has a real hole: WebRTC's
DTLS handshake is only as trustworthy as the SDP exchange that carries each
side's DTLS certificate fingerprint. If that exchange goes over an
untrusted rendezvous path (a relay server, a QR code photographed by
someone else, plain text typed across a network), an attacker who controls
that path can substitute their own fingerprint and sit in the middle — a
PIN that's only checked out-of-band, and never actually bound into the key
agreement, doesn't stop that.

windowcast's first credential is the device: the client device itself is
the identity, the same no matter who is sitting at it. This is the
Moonlight/GameStream shape: pair once with a device, stream to that device
from then on. The second is an account a person signs in with (a local or
OS account, LDAP, OpenID Connect, Kerberos), which registers the device's
key to the account instead of a PIN pinning it; see
[ACCOUNTS.md](ACCOUNTS.md). Either way the device key identifies the
endpoint and signs the session.

## Device credential: PIN-authenticated key exchange, not just a PIN check

Pairing uses [SPAKE2](https://datatracker.ietf.org/doc/html/rfc9382) (a
password-authenticated key exchange), seeded with a short PIN the host
displays. The PAKE run produces a strong shared secret *and* proves both
sides know the PIN — without the PIN, or anything equivalent to it, ever
crossing the wire, including the rendezvous/signaling path itself. See
`windowcast-pairing`.

That shared secret (put through HKDF-SHA256 to get a fixed-length key) then
authenticates each side's WebRTC DTLS fingerprint via HMAC-SHA256 *before*
the DTLS handshake proceeds. A substituted fingerprint fails this check —
the MITM is caught here, not discovered later. This is the same class of
technique [Magic Wormhole](https://magic-wormhole.readthedocs.io/) uses for
the same problem.

SPAKE2 deliberately does **not** reveal whether the two sides used the same
PIN at the key-derivation step itself (that's the point — no
password-guessing oracle). A wrong PIN instead makes both sides derive
*different* keys silently; it's the fingerprint-authentication step that
actually detects and fails on that. Skipping that step defeats the whole
design.

## How the descriptions are authenticated on the wire

`windowcast-transport::signaling` implements the two sections above and
the next one as one exchange over any byte stream (a LAN TCP socket today):

1. Both sides send `Hello`: protocol version, persistent Ed25519 public
   key, a fresh 32-byte nonce, and the client's mode (`Pair`, `Resume` or
   `Account`). The client sends the newest version it speaks; the host
   answers with the version the session runs at, the highest both speak
   and at least `MIN_PROTOCOL_VERSION`, or refuses with a zeroed key and
   its own newest. The version is not in the signed transcript (17 peers
   would not read one that is), so a tampered version can only move the
   session to another version both speak: it can turn features off, never
   weaken the handshake. A version with a security weakness therefore has
   to fall below `MIN_PROTOCOL_VERSION`.
2. `Pair` only: one SPAKE2 message each way, seeded with the PIN.
   `Account` only: the host's signed sign-in offer with a fresh HPKE key,
   and the client's credential sealed to it, sent only to a host key the
   client already trusts (ACCOUNTS.md, "Signing in on the wire").
3. The client's offer and the host's answer are each signed with the
   sender's identity key over a transcript of: a domain label, the
   description kind, the mode, both nonces, both public keys, a hash of
   the account sign-in (zeros without one), and the **complete SDP**. While pairing, each is also HMAC-SHA256-tagged with
   the PIN-derived key over the same transcript.

Authenticating the whole SDP rather than just the fingerprint line also
covers the ICE credentials and the media sections, so nothing in a
description can be swapped. The HMAC tag is what ties both public keys to
the PIN (only someone who knew the PIN can produce it over a transcript
naming their key); the signature proves the sender holds that key. On
`Resume` there is no tag, and the signer must already be pinned. The
nonces make every transcript unique, so a recorded exchange cannot be
replayed. webrtc's DTLS handshake then refuses any certificate whose
fingerprint differs from the one in the authenticated SDP.

A host that fails any check sends one generic "authentication failed"
and closes, so each wrong PIN costs a guesser a full connection, and the
reference agent withdraws its PIN after three failures. After the
connection is up, renegotiation (adding or removing a window track) rides
the control data channel inside the already-authenticated DTLS session.

## Device credential, every connection after the first: pinned Ed25519 identity

During that first PAKE-authenticated pairing, client and host each
generate a persistent Ed25519 keypair (`windowcast-identity`) if they don't
already have one, and exchange + pin public keys. Every later connection
authenticates via those pinned keys — sign a fresh nonce + DTLS fingerprint
at connect time — instead of repeating the PAKE/PIN. The PIN is a one-time
bootstrap, not something re-entered per session.

A paired peer's public key is a revocable grant (`TrustStore::revoke`), not
a permanent "once paired, forever trusted" record.

**One identity per computer, shared with droidtop-agent.** droidtop-agent,
the program that keeps a computer in step with droidtop on a handheld, uses
the same identity file and the same trusted-device list as the reference
app's host (`windowcast_identity::computer_dir`). It pairs with the same
exchange (`windowcast_pairing::exchange`) under its own label. So a device
paired with either program is trusted by both, and forgetting it in either
forgets it in both. Both write the list with `TrustStore::update`, against
what is on disk.

## Away from the LAN: addresses through third parties, never data

A host and a client it trusts find each other away from the LAN the way
Syncthing's devices do, with the code droidtop-agent uses too
(`windowcast-rendezvous`): each side learns the address its NAT gives its
rendezvous socket from public STUN servers, announces it to Syncthing's
global discovery under its discovery ID, looks the other up, and both send
towards each other until the NATs let a stream through. Only addresses go
to those servers. There is no relay of any kind: no TURN, no Syncthing
relays; when two NATs cannot be punched (both changing the port for every
destination), the session does not happen.

- **Who can be found.** A discovery ID is the SHA-256 of a certificate made
  from a key derived from the device's identity seed and the label
  `windowcast discovery certificate v1`; it reveals nothing about the
  identity itself. The two sides tell each other their IDs over a session
  they already trust (`ControlMessage::Rendezvous`, on the LAN first) and
  keep them beside the trust store (`remote-peers.json`, `remote-hosts.json`).
  A host looks up only clients it trusts and punches only towards them.
- **What the discovery servers learn.** That a device with this ID is at
  this address, as for any Syncthing device. They see no identity, no
  window, nothing of the session.
- **Signaling over the punched stream** is the same authenticated
  offer/answer as on the LAN: whoever sees or alters the datagrams cannot
  substitute a description. A host takes no pairing from away; only
  clients it already pinned get in.
- **The session** crosses the NATs with ICE, its candidates including the
  addresses STUN reports, inside the same DTLS-SRTP as on the LAN.
- **Off by default** on hosts ("Reachable away from home"); a client only
  looks for a paired host away when it does not answer on the LAN, unless
  told never to.

## Bulk media/data encryption

WebRTC mandates DTLS-SRTP. windowcast requires AES-128-GCM (hardware-
accelerated via AES-NI / ARMv8 Crypto Extensions on essentially every
target platform, including Android's ARM cores) as the SRTP cipher, with
ChaCha20-Poly1305 as the software fallback on cores without AES hardware
acceleration. Both are AEAD — authenticated and encrypted in one pass, not
a bolt-on MAC.

"Each window is its own channel" is where this matters for performance:
windowcast does **not** pay a new DTLS/ECDHE handshake per window. One
`PeerConnection` (one DTLS session, one ECDHE key agreement) per
client<->host session multiplexes every open window as a separate
track/data-channel within it — opening or closing a window is cheap (add
or remove a track), while the expensive asymmetric handshake happens once
per session. Every track rides the same already-negotiated AEAD keys via
SRTP's own per-packet nonce derivation, so windows stay cryptographically
independent streams without independent handshakes.

## Input reaches only the windows a session streams

Input from a client (pointer, keys, text, touch, gamepads) is accepted
only for windows that session is streaming: a pointer or touch event for
any other window is dropped, and keys and text go to the last streamed
window the client pointed at, never to whatever happens to have focus on
the host. A paired client therefore cannot drive a window it was not
given with them. Gamepads are different by nature: a session's pads are
virtual devices on the whole host (ViGEmBus or uinput), read by whatever
application reads pads, so they are accepted only while the session
streams a window and only while the host allows input, and they are
unplugged when the session ends. The clipboard is shared both ways when
the session policy and capture source allow remote input. View-only
sessions neither read nor write the host clipboard, and a session whose
consent is taken back stops at once, before it closes. Clipboard text is
bounded (`MAX_CLIPBOARD_BYTES`, 60 KiB) both ways. The Linux agent reads
and writes the Wayland clipboard only when its owner turns sharing on
(`--share-clipboard`, the app's "Share the clipboard"), and only text.

## Compatibility mode: third-party clients, each with its own login

A window in compatibility mode (docs/BACKENDS.md) is also served to
clients that are not windowcast sessions, which cannot use the pinned
identities above, so each endpoint has its own authentication, made for
that window and gone when compatibility mode ends: an RDP server with
TLS and NLA and a random 144-bit password; Moonlight's GameStream
pairing, completed only by the PIN typed in the host application;
VNC Authentication with a random eight-character password (DES, all RFB
offers: weaker than the others, and the host says so by listing it).
Only a session already streaming the window, and allowed to drive
windows, can turn it on; the host's owner can turn it on from the host.
Each endpoint drives only its one window, under the host's input
setting.

## Secure screen threat model

The design (owner, 2026-10-16, verbatim): "to resolve the potential security risk, we're going to build a second helper. It runs as a task under system, and will be controlled by the previously requested toggle. This means that instead of autonomously injecting input ..., we're asking the system if the user has provided permission, and using that permission if they did."

And: "We won't just run code as SYSTEM without user approval, we'll ask, and let them enable/disable in settings at their own leisure."

And: "It's not a new repo. It's part of the windowcast library, and applications can use it with it. Once we implement that helper code in windowcast, we can use the service in other applications, but THEY have to request and install the binary. This also massively cuts down on the amount of code with system permission, since the helper should broker connections, and perform two tasks: display the current secure screen, and input the text or mouseclicks provided. No risk of other application code running as system causing issues."

- The helper binary (`windowcast-secure-helper`) runs only as a scheduled task under SYSTEM; it is not a long-lived service the host drives freely.
- Each application (windowcast's own host, and later Pythia and droidtop-agent) requests and installs the binary through the client API; the binary itself performs no arbitrary command execution.
- Authenticode is not assumed. Installing an unsigned build makes the
  administrator's UAC approval of those reviewed helper bytes the install
  trust decision. After installation, the administrator-owned Program
  Files directory prevents the granting user from replacing either the
  broker or an allowed client; runtime checks do not mistake a signature
  for authorization.
- The permission gate (`HKLM\SOFTWARE\windowcast\SecureScreen`) requires administrator elevation to write. The helper re-reads it before every operation; if absent or 0, it refuses, logs the refusal, and exits.
- The named pipe (`\\.\pipe\windowcast-secure`) uses an explicit DACL:
  SYSTEM plus generic-read/FILE_WRITE_DATA for the granting SID. It checks
  each client's token SID, active-console session and image path. The
  client independently verifies the server is LocalSystem and exactly the
  installed helper before sending a request.
- Operations are a closed set: `capture_frame`, `send_input`, and `secure_desktop_state`. No other commands, file access, or code loading is permitted.
- Requests and replies use a length-prefixed binary codec. A request is at
  most 64 KiB, text at most 16 KiB, and a frame reply at most 128 MiB;
  unknown enum variants, empty input, malformed lengths and trailing
  payloads are refused before dispatch. `send_input` contains exactly one
  bounded action: Unicode text, an absolute pointer move, a left/right/middle
  button transition, or an Enter, Backspace, Tab, Escape or arrow-key
  transition. No modifier or other key can be represented.
- Task Scheduler starts LocalSystem in Session 0, which cannot see the
  interactive Winlogon desktop. The task therefore duplicates only its own
  token, sets `TokenSessionId` to `WTSGetActiveConsoleSessionId`, and starts
  only the installed helper in that console session. The broker verifies
  both LocalSystem (`S-1-5-18`) and the active session before opening its
  pipe. It serves only the console owned by the granting SID (or a console
  with no signed-in user) and exits if the session or protected grant
  changes.
- The pipe DACL is not the sole authorization check. For every connection,
  `GetNamedPipeClientProcessId`, `OpenProcessToken(TokenUser)`, and
  `QueryFullProcessImageNameW` must identify the granting SID, the active
  console session, and exactly
  `%ProgramFiles%\windowcast\windowcast-agent-windows.exe` or
  `windowcast-app.exe`. The Program Files parent is administrator-owned;
  a same-named executable elsewhere is refused.
- Enable captures, validates and displays the account SID before UAC
  elevation, then passes it to the elevated process. Task registration is
  direct through COM and creates no user-Temp XML. Install-directory DACLs
  allow only administrators and SYSTEM to replace binaries, and disable
  clears the grant before attempting task removal.
- The user's host remains unprivileged. It offers the synthetic
  `secure-desktop` entry only while Winlogon is the active input desktop,
  and sends that entry's bounded screen and input traffic over the
  authenticated local pipe. The helper refuses capture and input on the
  normal desktop, which remains the ordinary host's responsibility. Normal
  windows, commands, terminals, clipboard, audio and gamepads never pass
  through the SYSTEM broker.

## Authorization is separate from authentication

A pinned identity proves *who* is connecting, not *what* they're allowed to
see. A host agent is expected to maintain a per-identity grant list — by
default, prompting the host user to approve a new client's first request
for each window (or a coarser "this client may see any window" grant, at
the host user's choice) — independent of the transport/crypto layer
entirely. "Stream any window on my desktop" is a much bigger attack surface
than a fixed, host-configured allowlist, so this authorization step is not
optional scaffolding — it's load-bearing.
