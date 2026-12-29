"""Regression test: install.sh must quote the bin directory it writes into the
generated Desktop Entry Exec=, systemd ExecStart= and autostart Exec= lines.

Run:  python3 -I packaging/linux/test_install_quoting.py -v

Uses only a synthetic HOME and a fake package of stub scripts; the real
windowcast binaries, systemd and any device are never touched. A fake
`systemctl` on PATH just records its arguments.
"""
import os
import shutil
import subprocess
import tempfile
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
INSTALL = os.path.join(HERE, "install.sh")
BINS = "windowcast-agent-linux windowcast-app windowcast-client windowcast-testhost".split()
DESKTOP_T = os.path.join(HERE, "windowcast.desktop")
UNIT_T = os.path.join(HERE, "windowcast-agent.service")


def unescape_desktop_string(v):
    """Desktop Entry 'string' value escapes: \\s \\n \\t \\r \\\\ ."""
    out, i = [], 0
    m = {"s": " ", "n": "\n", "t": "\t", "r": "\r", "\\": "\\"}
    while i < len(v):
        if v[i] == "\\" and i + 1 < len(v) and v[i + 1] in m:
            out.append(m[v[i + 1]])
            i += 2
        else:
            out.append(v[i])
            i += 1
    return "".join(out)


def parse_desktop_exec(value):
    """Exec= per the Desktop Entry spec: string unescape, then split on
    unquoted spaces; inside "" only \\" \\` \\$ \\\\ are escapes; %% -> %."""
    s = unescape_desktop_string(value)
    args, cur, i, inq, have = [], [], 0, False, False
    while i < len(s):
        c = s[i]
        if inq:
            if c == "\\" and i + 1 < len(s) and s[i + 1] in '"`$\\':
                cur.append(s[i + 1])
                i += 2
                continue
            if c == '"':
                inq = False
            else:
                cur.append(c)
        elif c == '"':
            inq, have = True, True
        elif c == " ":
            if have or cur:
                args.append("".join(cur))
            cur, have = [], False
        elif c in "\t\n'><~|&;$*?#()`":
            raise ValueError("reserved char %r unquoted in Exec" % c)
        else:
            cur.append(c)
        i += 1
    if inq:
        raise ValueError("unterminated quote")
    if have or cur:
        args.append("".join(cur))
    out = []
    for a in args:  # pairwise, so "%%f" is a literal "%f", not a field code
        r, i = [], 0
        while i < len(a):
            if a[i] == "%":
                if a[i + 1:i + 2] != "%":
                    raise ValueError("field code left in %r" % a)
                r.append("%")
                i += 2
            else:
                r.append(a[i])
                i += 1
        out.append("".join(r))
    return out


def parse_systemd_execstart(value):
    """ExecStart= per systemd.service: words split on whitespace, "" and ''
    quote, C escapes apply, %% -> % and $$ -> $ ; a lone % or $ is a
    specifier / variable and would be expanded, so reject it."""
    args, cur, i, quote, have = [], [], 0, None, False
    esc = {"a": "\a", "b": "\b", "f": "\f", "n": "\n", "r": "\r", "t": "\t",
           "v": "\v", "\\": "\\", '"': '"', "'": "'", "s": " "}
    while i < len(value):
        c = value[i]
        if c == "\\" and i + 1 < len(value) and value[i + 1] in esc:
            cur.append(esc[value[i + 1]])
            have = True
            i += 2
            continue
        if c in "%$":
            if value[i:i + 2] != c + c:
                raise ValueError("unescaped %r in ExecStart" % c)
            cur.append(c)
            have = True
            i += 2
            continue
        if quote:
            if c == quote:
                quote = None
            else:
                cur.append(c)
        elif c in "\"'":
            quote, have = c, True
        elif c.isspace():
            if have or cur:
                args.append("".join(cur))
            cur, have = [], False
        else:
            cur.append(c)
        i += 1
    if quote:
        raise ValueError("unterminated quote")
    if have or cur:
        args.append("".join(cur))
    return args


def key_line(path, key):
    with open(path, encoding="utf-8") as f:
        for line in f:
            if line.startswith(key + "="):
                return line[len(key) + 1:].rstrip("\n")
    raise AssertionError("no %s= in %s" % (key, path))


class Base(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory(prefix="wc-quote-test-")
        cls.addClassCleanup(temp.cleanup)
        cls.root = temp.name
        cls.pkg = os.path.join(cls.root, "pkg")
        for d in ("bin", "share/applications", "share/systemd/user"):
            os.makedirs(os.path.join(cls.pkg, d))
        for b in BINS:  # stubs that just print their argv
            p = os.path.join(cls.pkg, "bin", b)
            with open(p, "w") as f:
                f.write('#!/bin/sh\nprintf "%s\\n" "$0" >"${WC_STUB_OUT:-/dev/null}"\n')
            os.chmod(p, 0o755)
        for src, dst in ((DESKTOP_T, "share/applications/windowcast.desktop"),
                         (UNIT_T, "share/systemd/user/windowcast-agent.service")):
            with open(src) as f, open(os.path.join(cls.pkg, dst), "w") as g:
                g.write(f.read())
        cls.fakebin = os.path.join(cls.root, "fakebin")
        os.makedirs(cls.fakebin)
        sc = os.path.join(cls.fakebin, "systemctl")
        with open(sc, "w") as f:
            f.write('#!/bin/sh\necho "$@" >>"$FAKE_SYSTEMCTL_LOG"\n'
                    'if [ "$2" = enable ] && [ "${FAIL_ENABLE:-}" = 1 ]; then exit 1; fi\n')
        os.chmod(sc, 0o755)
        cls.n = 0

    def install(self, home_name, prefix_name=None, *args, systemd=False):
        """Run install.sh in a fresh synthetic HOME; return (home, bindir, config)."""
        type(self).n += 1
        base = os.path.join(self.root, "case%d" % self.n)
        home = os.path.join(base, home_name)
        os.makedirs(home)
        env = {"HOME": home, "PATH": self.fakebin + ":/usr/bin:/bin",
               "FAKE_SYSTEMCTL_LOG": os.path.join(base, "systemctl.log"),
               "TMPDIR": self.root}
        argv = ["sh", INSTALL, "--from", self.pkg]
        bindir = os.path.join(home, ".local", "bin")
        if prefix_name is not None:
            prefix = os.path.join(base, prefix_name)
            argv += ["--prefix", prefix]
            bindir = prefix + "/bin"
        if systemd:
            rt = os.path.join(base, "run")
            os.makedirs(os.path.join(rt, "systemd"))
            env["XDG_RUNTIME_DIR"] = rt
        r = subprocess.run(argv + list(args), env=env, stdin=subprocess.DEVNULL,
                           capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        data = os.path.join(home, ".local/share")
        if prefix_name is not None:
            data = prefix + "/share"
        return home, bindir, os.path.join(home, ".config"), data

    def check_exec(self, args, bindir, name, style):
        """Structure of the parsed command line, plus really running it."""
        want = bindir + "/" + name
        if style == "env":
            self.assertEqual(args, ["/usr/bin/env", "--", want])
            if not os.path.exists("/usr/bin/env"):
                return
        else:
            self.assertEqual(args, [want])
        out = os.path.join(self.root, "direct-%d" % self.n)
        subprocess.run(args, env={"WC_STUB_OUT": out}, timeout=10, check=True)
        with open(out) as f:
            self.assertEqual(f.read().rstrip("\n"), want)

    def gio_launch(self, home, desktop_file, want):
        """Launch the entry with real GIO when `gio` exists; check the recorded path."""
        gio = shutil.which("gio", path="/usr/bin:/bin")
        if gio is None or not os.path.exists("/usr/bin/env"):
            return
        out = os.path.join(self.root, "gio-%d" % self.n)
        env = {"HOME": home, "PATH": "/usr/bin:/bin", "LC_ALL": "C.UTF-8",
               "XDG_DATA_HOME": os.path.join(home, ".local/share"),
               "XDG_CONFIG_HOME": os.path.join(home, ".config"),
               "XDG_CACHE_HOME": os.path.join(home, ".cache"),
               "WC_STUB_OUT": out}
        r = subprocess.run([gio, "launch", desktop_file], env=env, stdin=subprocess.DEVNULL,
                           capture_output=True, text=True, timeout=30)
        self.assertEqual(r.returncode, 0, r.stderr)
        for _ in range(100):  # the stub is started asynchronously
            if os.path.exists(out) and os.path.getsize(out):
                break
            time.sleep(0.05)
        with open(out) as f:
            self.assertEqual(f.read().rstrip("\n"), want)

    def verify_unit(self, unit):
        """Native systemd parser check; verifies only, starts nothing."""
        sa = shutil.which("systemd-analyze")
        if sa is None:
            return
        r = subprocess.run([sa, "verify", unit], env={"PATH": "/usr/bin:/bin"},
                           stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
        self.assertNotIn("special characters", r.stdout + r.stderr)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


# (HOME folder, --prefix folder or None, plain | direct (quoted) | env)
CASES = [
    ("plain", None, "plain"),
    ("plain", "plain", "plain"),
    ("home with space", None, "direct"),
    ("plain", "@BINDIR@", "plain"),  # a literal placeholder must not be substituted again
    ("plain", "my prefix", "direct"),
    ("plain", 'we ird "q" $HOME `x` \\ %f %%f \'s\' &;|<>*?#()~', "env"),
    ("home \\ $x %f", None, "env"),
]


class DesktopAndAutostart(Base):
    def test_menu_entry(self):
        for home_name, prefix, style in CASES:
            with self.subTest(home=home_name, prefix=prefix):
                home, bindir, _, data = self.install(home_name, prefix)
                f = os.path.join(data, "applications/windowcast.desktop")
                raw = key_line(f, "Exec")
                if style == "plain":  # exactly the old shape
                    self.assertEqual(raw, bindir + "/windowcast-app")
                self.check_exec(parse_desktop_exec(raw), bindir, "windowcast-app",
                                "env" if style == "env" else "plain")
                self.gio_launch(home, f, bindir + "/windowcast-app")

    def test_autostart_fallback(self):
        for home_name, prefix, style in CASES:
            with self.subTest(home=home_name, prefix=prefix):
                home, bindir, cfg, _ = self.install(home_name, prefix, "--autostart")
                f = os.path.join(cfg, "autostart/windowcast-agent.desktop")
                raw = key_line(f, "Exec")
                if style == "plain":  # always quoted, as packaging/linux/test.sh expects
                    self.assertEqual(raw, '"' + bindir + '/windowcast-agent-linux"')
                self.check_exec(parse_desktop_exec(raw), bindir, "windowcast-agent-linux",
                                "env" if style == "env" else "plain")
                self.gio_launch(home, f, bindir + "/windowcast-agent-linux")


class SystemdUnit(Base):
    def test_execstart(self):
        for home_name, prefix, style in CASES:
            with self.subTest(home=home_name, prefix=prefix):
                home, bindir, cfg, _ = self.install(home_name, prefix, "--autostart", systemd=True)
                f = os.path.join(cfg, "systemd/user/windowcast-agent.service")
                raw = key_line(f, "ExecStart")
                if style == "plain":
                    self.assertEqual(raw, bindir + "/windowcast-agent-linux")
                self.check_exec(parse_systemd_execstart(raw), bindir, "windowcast-agent-linux",
                                "env" if style == "env" else "plain")
                self.verify_unit(f)


class AutostartTransition(Base):
    def reinstall_with_systemd(self, home, fail=False):
        base = os.path.dirname(home)
        runtime = os.path.join(base, "runtime")
        os.makedirs(os.path.join(runtime, "systemd"))
        env = {"HOME": home, "PATH": self.fakebin + ":/usr/bin:/bin",
               "FAKE_SYSTEMCTL_LOG": os.path.join(base, "systemctl.log"),
               "XDG_RUNTIME_DIR": runtime, "TMPDIR": self.root,
               "FAIL_ENABLE": "1" if fail else "0"}
        result = subprocess.run(["sh", INSTALL, "--from", self.pkg, "--autostart"],
                                env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result

    def test_switch_to_systemd_removes_owned_xdg_start(self):
        home, _, cfg, data = self.install("transition", None, "--autostart")
        legacy = os.path.join(cfg, "autostart/windowcast-agent.desktop")
        manifest = os.path.join(data, "windowcast/install-manifest")
        self.assertTrue(os.path.isfile(legacy))
        self.reinstall_with_systemd(home)
        self.assertTrue(os.path.isfile(os.path.join(cfg, "systemd/user/windowcast-agent.service")))
        self.assertFalse(os.path.exists(legacy))
        with open(manifest) as f:
            self.assertNotIn("file\t" + legacy + "\n", f.readlines())

    def test_failed_enable_retains_owned_xdg_start(self):
        home, _, cfg, _ = self.install("transition-failed", None, "--autostart")
        legacy = os.path.join(cfg, "autostart/windowcast-agent.desktop")
        result = self.reinstall_with_systemd(home, fail=True)
        self.assertTrue(os.path.isfile(legacy))
        self.assertFalse(os.path.exists(os.path.join(cfg, "systemd/user/windowcast-agent.service")))
        self.assertIn("could not enable", result.stderr)
        self.assertIn("autostart entry", result.stdout)
        self.assertNotIn("systemd user unit", result.stdout)

    def test_failed_enable_without_previous_entry_reports_failure(self):
        home, _, cfg, _ = self.install("no-previous", None)
        result = self.reinstall_with_systemd(home, fail=True)
        self.assertFalse(os.path.exists(os.path.join(cfg, "systemd/user/windowcast-agent.service")))
        self.assertIn("could not enable the host agent at sign-in", result.stdout)
        self.assertNotIn("starts when you sign in", result.stdout)

    def test_unowned_xdg_entry_not_removed(self):
        home, _, cfg, _ = self.install("unowned", None)
        legacy = os.path.join(cfg, "autostart/windowcast-agent.desktop")
        os.makedirs(os.path.dirname(legacy))
        with open(legacy, "w") as f:
            f.write("user-managed entry")
        result = self.reinstall_with_systemd(home)
        self.assertIn("user-managed autostart entry", result.stderr)
        with open(legacy) as f:
            self.assertEqual(f.read(), "user-managed entry")


class Templates(Base):
    def test_package_templates_unchanged_shape(self):
        # build.sh substitutes these with plain sed; they must stay simple.
        self.assertEqual(key_line(DESKTOP_T, "Exec"), "@BINDIR@/windowcast-app")
        self.assertEqual(key_line(UNIT_T, "ExecStart"), "@BINDIR@/windowcast-agent-linux")


if __name__ == "__main__":
    unittest.main()
