#!/usr/bin/env python3
"""List the Wayland globals the compositor advertises (read-only).

A stand-in for `wayland-info` where that tool is not installed. It connects to
$WAYLAND_DISPLAY, asks for the registry, waits for one round trip, prints
"interface vN" per global, and disconnects. It binds nothing and changes
nothing. Standard library only.
"""
import os, socket, struct, sys

path = os.environ.get("WAYLAND_DISPLAY", "wayland-0")
if not path.startswith("/"):
    path = os.path.join(os.environ["XDG_RUNTIME_DIR"], path)
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(path)

def send(obj, opcode, payload=b""):
    s.sendall(struct.pack("=IHH", obj, opcode, 8 + len(payload)) + payload)

send(1, 1, struct.pack("=I", 2))  # wl_display.get_registry -> id 2
send(1, 0, struct.pack("=I", 3))  # wl_display.sync -> callback id 3

buf, globals_, done = b"", [], False
while not done:
    data = s.recv(65536)
    if not data:
        sys.exit("compositor closed the connection")
    buf += data
    while len(buf) >= 8:
        obj, op, size = struct.unpack("=IHH", buf[:8])
        if len(buf) < size:
            break
        body, buf = buf[8:size], buf[size:]
        if obj == 2 and op == 0:  # wl_registry.global
            name, n = struct.unpack("=II", body[:8])
            iface = body[8:8 + n - 1].decode()
            version = struct.unpack("=I", body[8 + ((n + 3) & ~3):][:4])[0]
            globals_.append((iface, version))
        elif obj == 3 and op == 0:  # wl_callback.done
            done = True
        elif obj == 1 and op == 0:
            sys.exit("wl_display.error: " + body.hex())
for iface, version in sorted(globals_):
    print(f"{iface} v{version}")
