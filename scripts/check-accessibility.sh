#!/bin/sh
set -eu

startup_only=false
if [ "${1:-}" = --startup-only ]; then
    startup_only=true
    shift
fi
if [ "$#" -ne 1 ]; then
    printf 'Usage: %s [--startup-only] /path/to/cosmic-files\n' "$0" >&2
    exit 2
fi

binary=$(realpath "$1")
if ! weston=$(command -v "${WESTON:-weston}"); then
    printf 'Weston 14 or later is required for this check.\n' >&2
    exit 2
fi
python=${PYTHON:-/usr/bin/python3}
registry=${ATSPI_REGISTRY:-/usr/libexec/at-spi2-registryd}
if [ ! -x "$binary" ]; then
    printf 'Missing executable: %s\n' "$binary" >&2
    exit 2
fi
if [ "$startup_only" = false ] && [ ! -x "$registry" ]; then
    printf 'Set ATSPI_REGISTRY to the path of at-spi2-registryd.\n' >&2
    exit 2
fi

sandbox=$(mktemp -d)
trap 'rm -rf -- "$sandbox"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

unset DISPLAY WAYLAND_DISPLAY WAYLAND_SOCKET AT_SPI_BUS_ADDRESS ATSPI_BUS_ADDRESS
unset DBUS_SESSION_BUS_ADDRESS NO_AT_BRIDGE
export XDG_CACHE_HOME="$sandbox/cache"
export XDG_CONFIG_HOME="$sandbox/config"
export XDG_DATA_HOME="$sandbox/data"
export XDG_STATE_HOME="$sandbox/state"
export XDG_RUNTIME_DIR="$sandbox/runtime"
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/unavailable-system-bus"
export GSETTINGS_BACKEND=memory
export GIO_USE_VFS=local
export GIO_USE_VOLUME_MONITOR=unix
export LIBGL_ALWAYS_SOFTWARE=1

mkdir -p "$sandbox/fixture"
mkdir -m 700 "$XDG_RUNTIME_DIR"
touch "$sandbox/fixture/cosmic-files-a11y-check.txt"

if dbus-run-session -- sh -eu -s "$binary" "$sandbox" "$weston" "$python" "$startup_only" "$registry" \
    3>&1 >"$sandbox/session.log" 2>&1 <<'SESSION'
binary=$1
sandbox=$2
weston=$3
python=$4
startup_only=$5
registry=$6
app_pid=
weston_pid=
registry_pid=

cleanup() {
    for pid in "$app_pid" "$registry_pid" "$weston_pid"; do
        if [ -n "$pid" ]; then
            kill "$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
        fi
    done
}

fail() {
    printf '%s\n' "$1" >&2
    for log in "$sandbox/weston.log" "$sandbox/registry.log" "$sandbox/app.log"; do
        if [ -f "$log" ]; then
            tail -30 "$log" >&2
        fi
    done
    exit 1
}

trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
export WAYLAND_DISPLAY=cosmic-files-a11y
"$weston" --backend=headless --renderer=pixman --shell=kiosk --no-config \
    --idle-time=0 --socket="$WAYLAND_DISPLAY" >"$sandbox/weston.log" 2>&1 &
weston_pid=$!

attempt=0
until [ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]; do
    kill -0 "$weston_pid" 2>/dev/null || fail 'Weston stopped before opening the socket.'
    attempt=$((attempt + 1))
    [ "$attempt" -lt 50 ] || fail 'Timed out waiting for the isolated Wayland socket.'
    sleep 0.1
done

if [ "$startup_only" = false ]; then
    bus=$(gdbus call --session --timeout 5 --dest org.a11y.Bus --object-path /org/a11y/bus \
        --method org.a11y.Bus.GetAddress) || fail 'Could not open the isolated AT-SPI bus.'
    AT_SPI_BUS_ADDRESS=$(printf '%s\n' "$bus" | sed -n "s/^('\(.*\)',)$/\1/p")
    case "$AT_SPI_BUS_ADDRESS" in
        "unix:path=$XDG_RUNTIME_DIR/"*) export AT_SPI_BUS_ADDRESS ;;
        *) fail 'AT-SPI did not return a socket in the isolated runtime directory.' ;;
    esac
    "$registry" >"$sandbox/registry.log" 2>&1 &
    registry_pid=$!

    attempt=0
    until [ "$(gdbus call --address "$AT_SPI_BUS_ADDRESS" --timeout 1 \
        --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
        --method org.freedesktop.DBus.NameHasOwner org.a11y.atspi.Registry)" = '(true,)' ]; do
        kill -0 "$registry_pid" 2>/dev/null || fail 'The isolated AT-SPI registry stopped.'
        attempt=$((attempt + 1))
        [ "$attempt" -lt 50 ] || fail 'Timed out waiting for the isolated AT-SPI registry.'
        sleep 0.1
    done
fi

WAYLAND_DEBUG=client "$binary" "$sandbox/fixture" >"$sandbox/app.log" 2>&1 &
app_pid=$!
attempt=0
until grep -q 'xdg_surface.*\.configure(' "$sandbox/app.log"; do
    kill -0 "$app_pid" 2>/dev/null || fail 'COSMIC Files stopped before its window was configured.'
    attempt=$((attempt + 1))
    [ "$attempt" -lt 150 ] || fail 'Timed out waiting for the COSMIC Files window.'
    sleep 0.1
done
printf 'Verified a COSMIC Files window on the isolated Wayland compositor.\n' >&3
[ "$startup_only" = false ] || exit 0

for property in IsEnabled ScreenReaderEnabled; do
    gdbus call --session --timeout 5 --dest org.a11y.Bus --object-path /org/a11y/bus \
        --method org.freedesktop.DBus.Properties.Set org.a11y.Status "$property" '<true>' \
        >/dev/null || fail 'Could not activate the isolated AT-SPI bus.'
done

timeout 20 "$python" - "$app_pid" >&3 <<'PY' || fail 'COSMIC Files did not expose the expected AT-SPI tree.'
import os
import sys
import time

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib

pid = int(sys.argv[1])
fixture = os.environ.get("ATSPI_EXPECTED_NAME", "cosmic-files-a11y-check.txt")
window_roles = {Atspi.Role.FRAME, Atspi.Role.WINDOW, Atspi.Role.DIALOG}
Atspi.init()
Atspi.set_timeout(1000, 1000)


def children(node):
    for index in range(node.get_child_count()):
        child = node.get_child_at_index(index)
        if child is not None:
            yield child


def descendants(root):
    pending = [root]
    while pending:
        node = pending.pop()
        yield node
        pending.extend(children(node))


deadline = time.monotonic() + 12
found_app = False
found_window = False
while time.monotonic() < deadline:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        sys.exit("The application exited during AT-SPI verification.")

    try:
        desktop = Atspi.get_desktop(0)
        if desktop is not None:
            for app in children(desktop):
                if app.get_process_id() != pid:
                    continue
                found_app = True
                for window in children(app):
                    if window.get_role() not in window_roles:
                        continue
                    found_window = True
                    for node in descendants(window):
                        if node.get_name() == fixture:
                            print(f"Verified AT-SPI window and fixture node ({node.get_role_name()}).")
                            sys.exit(0)
    except GLib.Error:
        # A node can disappear while the application replaces its widget tree.
        pass
    time.sleep(0.2)

sys.exit(f"Missing accessible fixture file (app={found_app}, window={found_window}).")
PY
SESSION
then
    exit 0
else
    tail -100 "$sandbox/session.log" >&2
    exit 1
fi
