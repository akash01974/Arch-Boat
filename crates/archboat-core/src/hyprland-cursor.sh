# Only change the private Hyprland instance actually feeding WayVNC.
# The viewer holds stdin open. EOF also restores the cursor after a GUI crash.
set -eu
umask 077
exec 9>"$XDG_RUNTIME_DIR/archboat-cursor.lock"
flock -n 9
vnc=$(pgrep -x wayvnc)
display=$(tr '\0' '\n' <"/proc/$vnc/environ" | sed -n 's/^WAYLAND_DISPLAY=//p')
case "$display" in
    ''|wayland-0) exit 1 ;;
    wayland-*) ;;
    *) exit 1 ;;
esac
for path in "$XDG_RUNTIME_DIR"/hypr/*; do
    [ -S "$path/.socket.sock" ] || continue
    [ "$(sed -n '2p' "$path/hyprland.lock")" = "$display" ] || continue
    instance=${path##*/}
    ctl() { timeout 2 hyprctl --instance "$instance" "$@"; }
    ctl monitors | grep -q '^Monitor HEADLESS-1 ' || continue
    # Do not override or later unhide an intentionally invisible pointer.
    ctl getoption cursor:invisible | grep -qx 'bool: false' || exit 1
    restore() {
        ctl eval 'hl.config({cursor={invisible=false}})' >/dev/null 2>&1 || ctl keyword cursor:invisible false >/dev/null 2>&1 || true
    }
    trap restore EXIT
    trap 'exit 0' TERM INT HUP
    ctl eval 'hl.config({cursor={invisible=true}})' >/dev/null 2>&1 || ctl keyword cursor:invisible true >/dev/null
    ctl getoption cursor:invisible | grep -qx 'bool: true'
    echo ready
    cat >/dev/null
    exit 0
done
exit 1
