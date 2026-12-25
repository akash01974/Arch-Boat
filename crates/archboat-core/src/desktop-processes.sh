# Common guest-side discovery for start, status, resize, app launch and stop.
# Scope lookups to the guest user and private display. Never count zombies.
set -eu
export LC_ALL=C
uid=$(id -u)
live() { pgrep -u "$uid" -r R,S,D,T,t,I "$@"; }
xvnc() { live -f '^(/[^ ]*/)?Xvnc :99 .*-rfbunixpath /tmp/runtime/desktop/vnc\.sock( |$)'; }
wayvnc() { live -f '^(/[^ ]*/)?wayvnc .*unix:/tmp/runtime/desktop/vnc\.sock( |$)'; }
xclients() { live --env DISPLAY=:99 -x "$1"; }
hypr() { live --env WAYLAND_DISPLAY=archboat-parent -x 'Hyprland|hyprland'; }
sway_pid() { live --env WLR_BACKENDS=headless -x sway; }
# Match the listening socket to the owning process. Stale filesystem nodes
# and forwarded host sockets are insufficient. No synthetic RFB connections.
listeners() {
    readlink /proc/"$1"/fd/* 2>/dev/null |
        awk 'NR==FNR {fd[$0]=1; next}
            $4=="00010000" && $5=="0001" && $6=="01" && fd["socket:[" $7 "]"] {print $8}' - /proc/net/unix
}
wayland_socket() {
    for pid in $(hypr || sway_pid || true); do
        for path in $(listeners "$pid" | grep -E '^/tmp/runtime/wayland-[1-9][0-9]*$'); do
            [ -S "$path" ] && [ ! -L "$path" ] || continue
            basename "$path"
            return 0
        done
    done
    return 1
}
# Older containers bind-mounted the entire host X11 directory. The host could
# also be using display :99. Never unlink a file on either mount.
private_x99() {
    [ ! -L /tmp/.X11-unix ] &&
        awk '$5=="/tmp/.X11-unix" || $5=="/tmp/.X11-unix/X99" {busy=1}
            END {exit busy}' /proc/self/mountinfo
}
clear_x99() {
    private_x99 || { echo "Display :99 overlaps a host mount. Recreate the container with a different host display." >&2; exit 1; }
    if live -f '^(/[^ ]*/)?Xvnc :99( |$)' >/dev/null ||
        awk '$4=="00010000" && $8=="/tmp/.X11-unix/X99" {live=1} END {exit !live}' /proc/net/unix; then
        echo "Display :99 is already in use." >&2
        exit 1
    fi
    rm -f /tmp/.X99-lock /tmp/.X11-unix/X99
}
