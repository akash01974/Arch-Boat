# Hyprland needs a Wayland or DRM backend in addition to its headless output.
# Use a private virtual KWin output, never the host's Wayland socket.
set -eu
umask 077
install -d -m700 "$HOME/.cache/archboat"
dir=$(mktemp -d "$HOME/.cache/archboat/virtual.XXXXXX")
# KWin's packaged file capabilities can exceed Docker's bounding set.
install -m700 /usr/bin/kwin_wayland "$dir/kwin_wayland"
"$dir/kwin_wayland" --virtual --width "$1" --height "$2" --socket archboat-parent &
parent=$!
cleanup() {
    kill "$parent" 2>/dev/null || true
    rm -f "$dir/kwin_wayland"
    rmdir "$dir"
}
trap cleanup EXIT
i=0
until test -S "$XDG_RUNTIME_DIR/archboat-parent"; do
    kill -0 "$parent"
    i=$((i + 1))
    test "$i" -lt 100
    sleep .05
done
WAYLAND_DISPLAY=archboat-parent dbus-run-session Hyprland
