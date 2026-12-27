> Historical design notes. Current protocol, implementation and explicit per-peer capability grants supersede any conflicting assumptions below.

# Plan: user-facing server, pairing and settings UI, from KDE's krdp

Source studied: `https://invent.kde.org/plasma/krdp`, tag `v6.8.4`
(commit `19ca5f2ee1f400c28de630dc82a94b58dd4687e6`), Plasma 6.8.4 source group.
The same tree is checked out read-only at `mytop-plasma/upstream/krdp` (the
Plasma-owning session's repo; byte-identical to the v6.8.4 tag when compared).
Only its **UI** is a source for windowcast. krdp's RDP server (FreeRDP,
PipeWire/portal capture, EI input) is **not** reused and is not a second
streaming path: windowcast is authoritative for streaming and remote access,
and windowcast's own pairing, identity and transport carry every session.

## What krdp's UI does (the patterns worth taking)

All in `src/kcm/` (a System Settings module, Kirigami QML over a C++ model
class `KcmKrdpServer` and a generated `KRDPServerSettings`):

1. **One switch for the server** ("Enable RDP server") that starts and stops
   a systemd user unit, with the unit's real state shown (`serverStatus`) and a
   warning banner when systemd is absent ("will require manual activation").
2. **Addresses to connect to**: the host's listen addresses in a selectable
   list, each with "Copy address to clipboard".
3. **Who may log in**: a user list with add, edit, delete dialogs; passwords
   kept in KWallet, not in the config file; a "current user via PAM" toggle;
   a keychain-error dialog when the wallet is unavailable.
4. **Server settings** grouped: start automatically on login, listening port,
   an "exclusive mode" (lock the host displays and give the remote user a
   virtual screen), quality slider labelled responsiveness to quality, and an
   "adjust automatically for network conditions" checkbox.
5. **Certificates**: generate automatically or pick files, with validation
   errors shown inline (`CertError`, `CertLoader`, `CodecError`).
6. **Change-requires-restart**: a `RestartServerWarning` banner when a setting
   that needs a restart has changed.
7. **Phone layout** (`main_phone.qml`) beside the desktop one.

## What maps to windowcast, and what does not

| krdp | windowcast equivalent | Notes |
| --- | --- | --- |
| Server on/off + systemd state | A host on/off with the real state of the host process or user unit; same banner when no service manager | Windowcast hosts run `windowcast-agent-linux` (`packaging/linux`); no unit state is shown in the app today (not exhaustively checked). |
| Addresses list + copy | Host addresses and the discovery ID, with copy; later the away-from-LAN reach | `HostControl` already knows what the host listens on. |
| User list + passwords | **Not a model to copy.** Windowcast authenticates *devices* (PIN pairing, then pinned keys) and optionally accounts (ACCOUNTS.md). The equivalent is a **trusted devices** list with revoke, and an accounts section when enabled. | No shared passwords for remote logins. |
| Password in KWallet | Nothing to store for device pairing; account credentials, if any, via the platform secret store | |
| Quality slider + adaptive | `host-core/src/quality.rs` adaptive quality already exists; expose bitrate cap, frame rate and the adaptive switch | `app/src/gui.rs` has `encoding_ui`. |
| Exclusive mode | A private session (`PrivateSession`, `agent-linux/src/private.rs`) is the existing analogue; whole-desktop exclusive mode is a later design | |
| Certificates | Not needed: the DTLS fingerprint is bound to the identity by the signed exchange. Show the host's identity fingerprint to verify by eye instead. | |
| PIN dialog | krdp has none (it logs in by password). Windowcast's PIN is the pairing UI to build: show PIN + expiry + lockout state; a "new PIN" action. | `gui.rs` shows the PIN today without expiry or lockout. |
| Pairing flow | New: a "pair a device" panel showing the PIN, the waiting/connected/failed state and the device's name, with accept/deny of the new device on the host. | I found no host-side confirmation step for a new device in `app/src/gui.rs`; confirm before relying on this. |

## Piece-by-piece verdicts

| krdp piece (file) | Verdict | Windowcast target |
| --- | --- | --- |
| Settings KCM shell (`kcmkrdpserver.*`, `main.qml`, `krdpserversettings.kcfg`) | **Take the layout, not the code**: groups Server / Quality / (no certificates). A typed settings struct with defaults and validation, one source of truth for the host panel. | `ui-model` settings struct; `ui-egui` panel; later `ui-kde` KCM reading the same struct. |
| Server on/off + `SystemdService` state + "no systemd" banner | **Take.** Real state beats a checkbox. | `ui-model` `ServiceState`; the host-process/unit control lives in `packaging/linux`, not the UI. |
| Listen addresses + copy button | **Take.** | `ui-model` addresses from `HostControl`; copy in each toolkit. |
| User list, `EditUserModal`, `DeleteUserModal`, `UsersModel` | **Do not take as a user/password list.** Re-express as a *trusted devices* list (device name, short fingerprint, last seen, revoke). Passwords do not exist in the device model. | `ui-model` `TrustedDevices`; revoke needs a `HostControl` action first. |
| `KeychainErrorDialog`, KWallet, PAM toggle | **Not worth taking** for devices. Revisit only for the optional accounts mode (ACCOUNTS.md). | none |
| Certificate group, `CertError`, `CertLoader` | **Not worth taking.** Windowcast binds the DTLS fingerprint to the identity in the signed exchange; show the host fingerprint instead. | `ui-model` fingerprint display. |
| `CodecError` (no H.264 support banner) | **Take the idea**: say plainly when the host cannot encode (no OpenH264, no hardware encoder) or the client cannot decode. | `ui-model` `Capability` warnings from `WindowSource::encoders`. |
| `RestartServerWarning` | **Take** for settings that need a host restart (listen port, away port). | `ui-model` `needs_restart` flag per setting. |
| Quality slider + adaptive checkbox | **Take**, mapped onto `Options` (fps, bitrate at 1080p) and the adaptive switch. | `ui-model` encoding settings. |
| Exclusive mode | **Defer**: the private session is the existing analogue; whole-desktop exclusive mode is a separate design (WHOLE-DESKTOP.md). | none yet |
| Status tray (`server/SessionController.cpp`: a `KStatusNotifierItem`, passive when idle, active with a connection, Quit) | **Take the behavior**: idle/connected indicator and a quit action, plus *who is connected and what they may do* (view, input, desktop input), which krdp does not show. | `ui-model` `Connections`; tray in the Lavender shell (`ui-kde`) and the egui window elsewhere. |
| Phone layout (`main_phone.qml`) | **Later**: Lilac/OniiDroid have their own shells; keep `ui-model` layout-free. | none |
| `Server`, `RdpConnection`, `VideoStream`, `PortalSession`, `EiConnection`, `Clipboard`, `InputHandler` | **Never**: the RDP server and portal capture. Windowcast's own transport, capture and input stay the only path. | none |

Authority: where krdp's UI implies a rule (a shared password, a certificate
to manage, input implied by a connection), windowcast's protocol and
authorization model win; the UI shows windowcast's model, including the
separate desktop-input grant in WHOLE-DESKTOP.md.

## Where it goes

Today all UI is one egui file (`app/src/gui.rs`, ~1,400 lines) that reaches
into `host.rs` and `client.rs`. Proposed crates, smallest first:

1. **`ui-model`** (no toolkit): view models and actions for the host panel —
   `HostPanel { running, addresses, pin: Option<PinState>, trusted_devices,
   streams, encoding, quality, input_grants }` — built from `HostControl`,
   plus the client panel's connect/pair state. All user-visible strings and
   state transitions here, so they are unit-testable. This is where krdp's
   patterns are re-expressed; no krdp code is copied.
2. **`ui-egui`**: the existing reference app's widgets, moved out of
   `gui.rs`, drawing `ui-model`. Keeps the cross-platform app working
   (Windows host and client, Linux).
3. **`ui-kde`** (later, optional): a thin Kirigami/KCM shell for Lavender
   that talks to the same model over a small C or D-Bus interface, so the host
   panel appears in System Settings the way krdp's does. This is the only
   place Qt and Kirigami appear, and the only place krdp's QML could be a
   direct visual reference.

The pairing PIN UI and the trusted-devices list (with revoke) are the first
slice: they are missing, they do not depend on any other open work, and they
are also what #116 ("host setup for end users: installer, tray app, pairing
PIN UI") asks for.

## Licensing

krdp's UI files carry `LGPL-2.1-only OR LGPL-3.0-only OR
LicenseRef-KDE-Accepted-LGPL`. The LGPL-3.0 option is GPL-3.0-compatible with
windowcast, so a later, deliberate copy of a file is possible with its SPDX
header and `NOTICE` entry kept. This plan does **not** copy any: the egui
rewrite takes the structure and the wording of the labels' *ideas*, not their
text or QML. Per-file headers must be re-read at copy time; this note checked
only the KCM files named above.

## First steps, in order

1. `ui-model` with the pairing PIN state (PIN, expiry, lockout) and the trusted
   devices list, tested without a window.
2. Revoke and confirm-new-device actions in `HostControl` (`host-core`), since
   a UI cannot offer what the host cannot do.
3. Move `gui.rs`'s host panel onto `ui-model` as `ui-egui`.
4. Addresses, copy, and the on/off state with a real service status.
5. Only then the KDE shell.

## Not done here

No crate was created and no UI code changed: this is the plan. Nothing in it
has run.
