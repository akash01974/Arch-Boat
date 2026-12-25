# Runs as the guest user, only on a new private desktop session.
image=/home/dev/.local/share/backgrounds/archboat-harbor.png
[ -s "$image" ] || exit 0
case "$1" in
  xfce4)
    for attempt in $(seq 1 40); do
      pid=$(pgrep -n -x xfdesktop) || { sleep .25; continue; }
      export DBUS_SESSION_BUS_ADDRESS=$(tr '\0' '\n' < "/proc/$pid/environ" | sed -n 's/^DBUS_SESSION_BUS_ADDRESS=//p')
      [ -n "$DBUS_SESSION_BUS_ADDRESS" ] || exit 1
      # A fresh Xvnc session has no backdrop properties until the first change.
      key=/backdrop/screen0/monitorVNC-0/workspace0/last-image
      if ! xfconf-query -c xfce4-desktop -p "$key" >/dev/null 2>&1; then
        xfconf-query -c xfce4-desktop -p "$key" -n -t string -s "$image"
      fi
      exit
    done ;;
  sway)
    [ ! -f /home/dev/.config/sway/config ] || exit 0
    pid=$(pgrep -u "$(id -u)" --env WLR_BACKENDS=headless -x sway | head -n 1 || true)
    sock="${XDG_RUNTIME_DIR:-/tmp/runtime}/sway-ipc.$(id -u).${pid}.sock"
    if [ -n "$pid" ] && [ -S "$sock" ] && command -v swaymsg >/dev/null 2>&1; then
      exec timeout 3 swaymsg -s "$sock" "output * bg $image fill"
    fi
    pkill -u "$(id -u)" -f "swaybg -i $image" 2>/dev/null || true
    exec swaybg -i "$image" -m fill ;;
  hyprland)
    if [ -f /home/dev/.config/hypr/hyprland.conf ] && grep -q 'hyprpaper\|swaybg' /home/dev/.config/hypr/hyprland.conf; then
      exit 0
    fi
    pkill -u "$(id -u)" -f "swaybg -i $image" 2>/dev/null || true
    exec swaybg -i "$image" -m fill ;;
  *)
    [ ! -f /home/dev/.fehbg ] || exit 0
    exec feh --no-fehbg --bg-fill "$image" ;;
esac
