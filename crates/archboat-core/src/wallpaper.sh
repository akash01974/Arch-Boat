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
  sway|hyprland)
    [ ! -f "/home/dev/.config/$1/config" ] || exit 0
    [ "$1" != hyprland ] || ! grep -q 'hyprpaper\|swaybg' /home/dev/.config/hypr/hyprland.conf || exit 0
    exec swaybg -i "$image" -m fill ;;
  *)
    [ ! -f /home/dev/.fehbg ] || exit 0
    exec feh --no-fehbg --bg-fill "$image" ;;
esac
