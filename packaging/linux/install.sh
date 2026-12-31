#!/bin/sh
# Installs windowcast for the current user. No root and no package manager.
#
#   sh install.sh [options]
#
# Run it from an unpacked windowcast-linux-<arch>.tar.zst, or download it
# alone (it then fetches the tarball for this machine from the latest release
# and checks it against the release's SHA256SUMS-linux):
#
#   curl -fsSL https://github.com/mytop-project/windowcast/releases/latest/download/install.sh | sh
#   curl -fsSL .../install.sh | sh -s -- --autostart
#
# Everything it creates is listed in ~/.local/share/windowcast/install-manifest,
# and uninstall.sh (copied there too) removes exactly that.
set -eu

# ---- this project ---------------------------------------------------------
NAME=windowcast
REPO=mytop-project/windowcast
BINS="windowcast-agent-linux windowcast-app windowcast-client windowcast-testhost"
DESKTOP_ID=windowcast
SUMS=SHA256SUMS-linux
UNIT=windowcast-agent.service
# ---------------------------------------------------------------------------

TAB=$(printf '\t')

usage() {
    cat <<'EOF'
Usage: install.sh [options]

Installs windowcast-agent-linux, windowcast-app, windowcast-client and
windowcast-testhost for the current user.

  --prefix DIR     install under DIR/bin and DIR/share instead of ~/.local
  --autostart      also start the host agent when you sign in (a systemd
                   user unit, or an XDG autostart entry without systemd)
  --no-desktop     skip the menu entry
  --from DIR       use an unpacked tarball in DIR
  --tarball FILE   use this .tar.zst instead of downloading one
  --release TAG    download that release (default: the latest)
  --base-url URL   download from this folder URL instead of GitHub
                   (a mirror; the folder holds the tarball and the sums file)
  -h, --help       this text

Remove it again with uninstall.sh (kept in ~/.local/share/windowcast/).
EOF
}

say() { printf '%s\n' "$*"; }
warn() { printf 'install: %s\n' "$*" >&2; }
die() {
    printf 'install: %s\n' "$*" >&2
    exit 1
}

PREFIX=""
FROM=""
TARBALL=""
RELEASE=""
BASE_URL=""
AUTOSTART=0
DESKTOP=1
while [ $# -gt 0 ]; do
    case $1 in
    --prefix | --from | --tarball | --release | --base-url)
        [ $# -ge 2 ] || die "$1 needs a value"
        case $1 in
        --prefix) PREFIX=$2 ;;
        --from) FROM=$2 ;;
        --tarball) TARBALL=$2 ;;
        --release) RELEASE=$2 ;;
        --base-url) BASE_URL=$2 ;;
        esac
        shift 2
        ;;
    --prefix=*) PREFIX=${1#*=} && shift ;;
    --from=*) FROM=${1#*=} && shift ;;
    --tarball=*) TARBALL=${1#*=} && shift ;;
    --release=*) RELEASE=${1#*=} && shift ;;
    --base-url=*) BASE_URL=${1#*=} && shift ;;
    --autostart) AUTOSTART=1 && shift ;;
    --no-desktop) DESKTOP=0 && shift ;;
    -h | --help) usage && exit 0 ;;
    *) usage >&2 && die "unknown option $1" ;;
    esac
done

[ -n "${HOME:-}" ] || die "HOME is not set"
case $PREFIX in "" | /*) ;; *) die "--prefix must be an absolute path" ;; esac

if [ -n "$PREFIX" ]; then
    BIN_DIR=$PREFIX/bin
    DATA_HOME=$PREFIX/share
else
    [ "$(id -u)" != 0 ] || die "this is a per-user install; as root use the .deb or .rpm, or --prefix /usr/local"
    BIN_DIR=$HOME/.local/bin
    DATA_HOME=${XDG_DATA_HOME:-$HOME/.local/share}
fi
CONFIG_HOME=${XDG_CONFIG_HOME:-$HOME/.config}
STATE_DIR=$DATA_HOME/$NAME
MANIFEST=$STATE_DIR/install-manifest

for p in "$BIN_DIR" "$DATA_HOME" "$CONFIG_HOME"; do
    case $p in *"$TAB"* | *"
"*) die "a path with a tab or newline in it cannot be recorded: $p" ;; esac
done

WORK=$(mktemp -d)
cleanup() {
    if [ -n "$WORK" ]; then rm -rf -- "$WORK"; fi
}
trap cleanup EXIT
trap 'exit 1' INT TERM
ENTRIES=$WORK/entries
: >"$ENTRIES"

# ---- where the files come from --------------------------------------------
fetch() { # url dest
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL --retry 3 -o "$2" "$1"
    elif command -v wget >/dev/null 2>&1; then
        wget -q -O "$2" "$1"
    else
        die "need curl or wget to download $1"
    fi
}

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | cut -d' ' -f1
    else
        die "need sha256sum or shasum to check the download"
    fi
}

unpack() { # tarball dir
    if command -v zstd >/dev/null 2>&1; then
        zstd -dc "$1" | tar -xf - -C "$2"
    elif tar --zstd -xf "$1" -C "$2" 2>/dev/null; then
        :
    else
        die "need zstd (or a tar that reads .tar.zst) to unpack $1"
    fi
}

arch() {
    case $(uname -m) in
    x86_64 | amd64) echo x86_64 ;;
    aarch64 | arm64) echo aarch64 ;;
    *) die "no build for $(uname -m); there are x86_64 and aarch64" ;;
    esac
}

SRC=
if [ -n "$FROM" ]; then
    SRC=$FROM
elif [ -z "$TARBALL" ] && [ -f "$0" ]; then
    here=$(cd "$(dirname "$0")" && pwd)
    first=${BINS%% *}
    if [ -x "$here/bin/$first" ]; then SRC=$here; fi
fi
if [ -z "$SRC" ]; then
    mkdir "$WORK/x"
    if [ -z "$TARBALL" ]; then
        file=$NAME-linux-$(arch).tar.zst
        if [ -n "$BASE_URL" ]; then
            base=${BASE_URL%/}
        elif [ -n "$RELEASE" ]; then
            base=https://github.com/$REPO/releases/download/$RELEASE
        else
            base=https://github.com/$REPO/releases/latest/download
        fi
        say "Downloading $file from $base"
        fetch "$base/$file" "$WORK/$file"
        fetch "$base/$SUMS" "$WORK/$SUMS"
        want=$(grep " \*\{0,1\}$file\$" "$WORK/$SUMS" | cut -d' ' -f1 | head -n1)
        [ -n "$want" ] || die "$file is not in the release's $SUMS"
        [ "$(sha256_of "$WORK/$file")" = "$want" ] || die "$file does not match its SHA-256 in $SUMS; not installing it"
        say "Checked against $SUMS."
        TARBALL=$WORK/$file
    fi
    unpack "$TARBALL" "$WORK/x"
    SRC=$(find "$WORK/x" -mindepth 1 -maxdepth 1 -type d | head -n1)
    [ -n "$SRC" ] || die "$TARBALL holds no directory"
fi
for b in $BINS; do
    [ -f "$SRC/bin/$b" ] || die "$SRC/bin/$b is missing; not a $NAME package directory"
done
VERSION=unknown
if [ -f "$SRC/VERSION" ]; then VERSION=$(head -n1 "$SRC/VERSION"); fi

# ---- putting files down, and writing them into the manifest ----------------
mk_dir() { # a directory and any missing parents; the ones made are recorded
    d=$1
    missing=
    while [ -n "$d" ] && [ "$d" != / ] && [ ! -d "$d" ]; do
        missing="$d
$missing"
        d=$(dirname "$d")
    done
    [ -n "$missing" ] || return 0
    printf '%s' "$missing" | while IFS= read -r m; do
        [ -n "$m" ] || continue
        mkdir "$m"
        printf 'dir\t%s\n' "$m" >>"$ENTRIES"
    done
}

put() { # source destination mode
    mk_dir "$(dirname "$2")"
    if [ -e "$2" ] || [ -L "$2" ]; then replaced="$replaced  $2
"; fi
    cp "$1" "$2.new.$$"
    chmod "$3" "$2.new.$$"
    mv -f "$2.new.$$" "$2"
    printf 'file\t%s\n' "$2" >>"$ENTRIES"
}

# Reinstalling over an earlier install keeps its entries, so one uninstall
# still removes everything.
if [ -f "$MANIFEST" ]; then grep -E "^(file|dir)$TAB" "$MANIFEST" >>"$ENTRIES" || true; fi

replaced=
for b in $BINS; do put "$SRC/bin/$b" "$BIN_DIR/$b" 755; done
# The shared library the programs link, where their RUNPATH looks: lib/windowcast beside bin.
for l in "$SRC"/lib/windowcast/*; do
    [ -f "$l" ] || continue
    put "$l" "$(dirname "$BIN_DIR")/lib/windowcast/$(basename "$l")" 755
done
if [ -f "$SRC/uninstall.sh" ]; then put "$SRC/uninstall.sh" "$STATE_DIR/uninstall.sh" 755; fi

# The bin directory goes into three kinds of generated entries, each with its
# own quoting. A path of only plain characters is written as it is.
plain_path() { case $1 in *[!A-Za-z0-9_./:+@,=-]*) return 1 ;; esac; }
# Plain characters and spaces: one double-quoted word, nothing to escape.
spaced_path() { case $1 in *[!A-Za-z0-9_./:+@,=' '-]*) return 1 ;; esac; }

# Desktop Entry Exec=: a double-quoted argument where " ` $ \ take a backslash,
# then the file's string escaping doubles every backslash; % is a field code.
desktop_exec_dir() {
    printf '%s' "$1" | sed -e 's/[\\"`$]/\\&/g' -e 's/\\/\\\\/g' -e 's/%/%%/g'
}
# systemd ExecStart=: a double-quoted word with C escapes; % and $ are specifiers.
systemd_exec_dir() {
    printf '%s' "$1" | sed -e 's/[\\"]/\\&/g' -e 's/%/%%/g' -e 's/\$/$$/g'
}
sed_repl() { printf '%s' "$1" | sed 's/[\\&|]/\\&/g'; }

# exec_style KIND ALWAYS_QUOTE sets pre, q and esc for BIN_DIR, so that
# $pre$q$esc/PROGRAM$q starts the command line. KIND is desktop or systemd.
# Plain paths stay as written (quoted only if ALWAYS_QUOTE is 1); paths with
# spaces are one quoted word; anything else goes through /usr/bin/env -- (no
# shell), because GIO and systemd refuse a program whose own path has special
# characters, while env takes it as an ordinary quoted argument.
exec_style() {
    pre=
    q=
    esc=$BIN_DIR
    if plain_path "$BIN_DIR"; then
        if [ "$2" = 1 ]; then q='"'; fi
    elif spaced_path "$BIN_DIR"; then
        q='"'
    else
        pre='/usr/bin/env -- '
        q='"'
        if [ "$1" = desktop ]; then esc=$(desktop_exec_dir "$BIN_DIR"); else esc=$(systemd_exec_dir "$BIN_DIR"); fi
    fi
}

# fill_template KIND SRC DEST: the program path on an Exec=/ExecStart= line is
# quoted as a whole; the rest is kept as written.
fill_template() {
    exec_style "$1" 0
    esc=$(sed_repl "$esc")
    # After a command line is filled in, `t` skips the rest of the script for
    # that line, so the path just written is never substituted a second time.
    sed -e "s|^\(Exec=\)@BINDIR@/\([A-Za-z0-9_.-]*\)|\1$pre$q$esc/\2$q|" -e t \
        -e "s|^\(ExecStart=\)@BINDIR@/\([A-Za-z0-9_.-]*\)|\1$pre$q$esc/\2$q|" -e t \
        -e "s|@BINDIR@|$esc|g" "$2" >"$3"
}

if [ "$DESKTOP" = 1 ] && [ -f "$SRC/share/applications/$DESKTOP_ID.desktop" ]; then
    fill_template desktop "$SRC/share/applications/$DESKTOP_ID.desktop" "$WORK/$DESKTOP_ID.desktop"
    put "$WORK/$DESKTOP_ID.desktop" "$DATA_HOME/applications/$DESKTOP_ID.desktop" 644
fi

# Remove a file record after removing the exact installed file. Keep directory
# records so uninstall can still tidy the empty directories we created.
forget_file() {
    grep -Fxv "file$TAB$1" "$ENTRIES" >"$WORK/entries.filtered" || [ "$?" = 1 ]
    mv -f "$WORK/entries.filtered" "$ENTRIES"
}

# ---- starting at sign-in: the host agent -----------------------------------
if [ "$AUTOSTART" = 1 ]; then
    if [ -d "${XDG_RUNTIME_DIR:-/nonexistent}/systemd" ] && command -v systemctl >/dev/null 2>&1 && [ -f "$SRC/share/systemd/user/$UNIT" ]; then
        fill_template systemd "$SRC/share/systemd/user/$UNIT" "$WORK/$UNIT"
        unit_path=$CONFIG_HOME/systemd/user/$UNIT
        legacy=$CONFIG_HOME/autostart/$NAME-agent.desktop
        fresh_unit=0
        if [ ! -e "$unit_path" ] && [ ! -L "$unit_path" ]; then fresh_unit=1; fi
        put "$WORK/$UNIT" "$unit_path" 644
        systemctl --user daemon-reload || true
        if systemctl --user enable "$UNIT"; then
            # Reinstalling on a systemd session must not start a second agent
            # through the older XDG entry we installed. Never remove an
            # unrecorded, user-managed entry.
            if [ -f "$MANIFEST" ] && grep -Fxq "file$TAB$legacy" "$MANIFEST"; then
                rm -f -- "$legacy"
                forget_file "$legacy"
            elif [ -e "$legacy" ] || [ -L "$legacy" ]; then
                warn "kept the user-managed autostart entry $legacy; check that it does not start a second agent"
            fi
            AUTOSTART_HOW="systemd user unit $UNIT"
        else
            warn "could not enable $UNIT; keeping the existing sign-in configuration"
            # Roll back only a new unit; do not remove a previously present
            # unit on failure.
            if [ "$fresh_unit" = 1 ]; then
                systemctl --user disable "$UNIT" >/dev/null 2>&1 || true
                rm -f -- "$unit_path"
                forget_file "$unit_path"
                systemctl --user daemon-reload || true
            fi
            if [ -f "$legacy" ]; then
                AUTOSTART_HOW="autostart entry in $CONFIG_HOME/autostart"
            else
                AUTOSTART_HOW=
            fi
        fi
    else
        exec_style desktop 1
        agent_exec=$pre$q$esc/windowcast-agent-linux$q
        {
            printf '[Desktop Entry]\nType=Application\nName=windowcast host agent\n'
            printf 'Comment=Streams the windows of this session to windowcast clients\n'
            printf 'Exec=%s\nTerminal=false\nX-GNOME-Autostart-enabled=true\n' "$agent_exec"
        } >"$WORK/autostart.desktop"
        put "$WORK/autostart.desktop" "$CONFIG_HOME/autostart/$NAME-agent.desktop" 644
        AUTOSTART_HOW="autostart entry in $CONFIG_HOME/autostart"
    fi
fi

# ---- the manifest ----------------------------------------------------------
mk_dir "$STATE_DIR"
{
    printf '# %s install manifest 1\n# version %s\n' "$NAME" "$VERSION"
    sort -u "$ENTRIES"
} >"$WORK/manifest"
cp "$WORK/manifest" "$MANIFEST.new.$$"
mv -f "$MANIFEST.new.$$" "$MANIFEST"

say "Installed $NAME $VERSION for $(id -un):"
for b in $BINS; do say "  $BIN_DIR/$b"; done
[ "$DESKTOP" = 0 ] || say "  menu entry under $DATA_HOME"
if [ "$AUTOSTART" = 1 ]; then
    if [ -n "$AUTOSTART_HOW" ]; then
        say "  the host agent starts when you sign in ($AUTOSTART_HOW)"
    else
        say "  could not enable the host agent at sign-in; see the warning above"
    fi
fi
if [ -n "$replaced" ]; then
    printf 'Replaced files that were already there:\n%s' "$replaced"
fi
say "  manifest: $MANIFEST"
case ":$PATH:" in
*":$BIN_DIR:"*) ;;
*) say "Note: $BIN_DIR is not on your PATH; add it to run $NAME by name." ;;
esac
say "To remove everything this installed: $STATE_DIR/uninstall.sh   (add --purge to delete your data as well)"
