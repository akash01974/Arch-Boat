# KWin bootstraps Aquamarine, but its nested output can stop presenting
# frames while input keeps working. Give WayVNC a native headless output.
set -eu
ctl() { hyprctl --instance 0 "$@"; }
has_output() { ctl monitors | grep -q "^Monitor $1 "; }
wait_output() {
    i=0
    until has_output "$1"; do
        i=$((i+1))
        [ "$i" -lt 60 ] || { echo "Hyprland output $1 unavailable" >&2; exit 1; }
        sleep .1
    done
}
workspace=''
if ! has_output HEADLESS-1; then
    wait_output WAYLAND-1
    workspace=$(ctl activeworkspace | awk '/^workspace / {print ($2=="ID" ? $3 : $2); exit}')
    ctl output create headless
    wait_output HEADLESS-1
fi
ctl eval "hl.monitor({output='HEADLESS-1',mode='${1}@60',position='0x0',scale=${2:-1}}); hl.monitor({output='WAYLAND-1',disabled=true})" 2>/dev/null || {
    ctl keyword monitor "HEADLESS-1,${1}@60,0x0,${2:-1}" >/dev/null
    ctl keyword monitor "WAYLAND-1,disable" >/dev/null
}
# Wait for workspace migration before restoring the previous active workspace.
i=0
while has_output WAYLAND-1; do
    i=$((i+1))
    [ "$i" -lt 30 ] || { echo "Hyprland bootstrap output still active" >&2; exit 1; }
    sleep .1
done
case "$workspace" in
    ''|*[!0-9]*) ;;
    *) ctl eval "hl.dispatch(hl.dsp.focus({workspace=$workspace}))" 2>/dev/null || ctl dispatch workspace "$workspace" >/dev/null || true ;;
esac
i=0
until ctl monitors | grep -A1 '^Monitor HEADLESS-1 ' | grep -q "^[[:space:]]*$1@"; do
    i=$((i+1))
    [ "$i" -lt 30 ] || { echo "Hyprland could not apply $1" >&2; exit 1; }
    sleep .1
done
