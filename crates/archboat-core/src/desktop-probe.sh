# Emit key=value records, leaving absent observations out. A failed Docker exec
# is an error, distinct from a live guest with no desktop.
details=$1
shift
if [ "$details" = full ]; then
    if [ "$#" -gt 0 ] && pacman -T -- "$@" >/dev/null 2>&1; then echo packages=1; fi
    if [ -S /tmp/runtime/pulse-dir/native ]; then echo audio=1; fi
fi
if command -v socat >/dev/null; then echo socat=1; fi
server=
wm=
if pid=$(xvnc); then
    server=xvnc
elif pid=$(wayvnc); then
    server=wayvnc
fi
if [ -n "$server" ]; then
    echo "server=$server"
    socket=/tmp/runtime/desktop/vnc.sock
    if [ -S "$socket" ] && [ ! -L "$socket" ] && listeners "$pid" | grep -Fxq "$socket"; then
        stat -c 'socket=%d:%i' "$socket"
    fi
fi

if hypr >/dev/null; then
    wm=hyprland
elif sway_pid >/dev/null; then
    wm=sway
elif live --env ARCHBOAT_CUSTOM_DESKTOP=1 >/dev/null; then
    wm=custom
else
    name=$(live --env DISPLAY=:99 -lx 'xfce4-session|i3|bspwm|openbox|awesome|fluxbox' | awk 'NR==1 {print $2}')
    case "$name" in
        xfce4-session) wm=xfce4 ;;
        *) wm=$name ;;
    esac
fi
if [ -n "$wm" ]; then echo "wm=$wm"; fi
[ -n "$server" ] && [ -n "$wm" ] || exit 0
issue() { echo "issue=$1"; exit 0; }

if [ "$server" = wayvnc ]; then
    display=$(wayland_socket) || issue "The private compositor has no listening Wayland socket."
    tr '\0' '\n' <"/proc/$pid/environ" | grep -Fxq "WAYLAND_DISPLAY=$display" ||
        issue "WayVNC is attached to a different compositor."
    echo "display=$display"
    # Check the output actually being captured, not just a compositor process.
    outputs=$(timeout 2 wayvncctl output-list) || issue "WayVNC is not responding."
    size=$(printf '%s\n' "$outputs" | sed -nE 's/^\* HEADLESS-1: .*\(([0-9]+x[0-9]+)\)$/\1/p')
    [ -n "$size" ] || issue "WayVNC is not capturing HEADLESS-1."
    case "$wm" in
        hyprland) timeout 2 hyprctl --instance 0 monitors | grep -q '^Monitor HEADLESS-1 ' ||
            issue "Hyprland has no responsive HEADLESS-1 output." ;;
        sway) timeout 2 swaymsg -s "$XDG_RUNTIME_DIR/sway-ipc.$uid.$(sway_pid).sock" -t get_outputs -r |
            grep -Eq '"name"[[:space:]]*:[[:space:]]*"HEADLESS-1"' ||
            issue "Sway has no responsive HEADLESS-1 output." ;;
        *) issue "WayVNC has no matching compositor." ;;
    esac
    echo "resolution=$size"
    exit 0
fi

size=$(timeout 2 xrandr --current | awk '/^Screen 0:/ {gsub(/,/,"",$10); print $8 "x" $10; exit}')
[ -n "$size" ] || issue "Xvnc is not responding on display :99."
echo "resolution=$size"
if [ "$wm" = xfce4 ]; then
    xclients xfwm4 >/dev/null || issue "XFCE is missing its window manager (xfwm4)."
    ids=$(timeout 2 xprop -root _NET_CLIENT_LIST | grep -oE '0x[1-9a-fA-F][0-9a-fA-F]*' | head -16 || true)
    mapped=false
    for window in $ids; do
        if command -v xwininfo >/dev/null; then
            timeout 1 xwininfo -id "$window" 2>/dev/null | grep -q 'Map State: IsViewable' || continue
        else
            # Older ArchBoat images only installed xprop.
            timeout 1 xprop -id "$window" WM_STATE 2>/dev/null | grep -q 'window state: Normal' || continue
        fi
        mapped=true
        break
    done
    "$mapped" || issue "XFCE has no viewable managed windows on display :99."
fi
if [ "$details" = full ]; then
    timeout 3 glxinfo -B 2>/dev/null | sed -n 's/^OpenGL renderer string: /renderer=/p'
fi
