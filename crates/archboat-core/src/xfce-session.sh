if [ -n "${ARCHBOAT_XFT_DPI:-}" ]; then
    if command -v xrdb >/dev/null 2>&1; then
        printf 'Xft.dpi: %s\n' "$ARCHBOAT_XFT_DPI" | xrdb -merge 2>/dev/null || true
    fi
    (
        for attempt in $(seq 1 40); do
            sleep .25
            pid=$(pgrep --env DISPLAY=:99 -r R,S,D -n -x xfsettingsd) || continue
            bus=$(tr '\0' '\n' <"/proc/$pid/environ" | sed -n 's/^DBUS_SESSION_BUS_ADDRESS=//p')
            [ -n "$bus" ] || continue
            DBUS_SESSION_BUS_ADDRESS="$bus" xfconf-query -c xsettings -p /Xft/DPI -n -t int -s "$ARCHBOAT_XFT_DPI" 2>/dev/null || true
            exit 0
        done
    ) &
fi
# Run the recovery helper inside XFCE's private D-Bus session. Some saved
# sessions restore the panel and desktop but omit xfwm4.
(
    for attempt in $(seq 1 40); do
        sleep .25
        pgrep --env DISPLAY=:99 -r R,S,D -x xfwm4 >/dev/null && exit 0
        pid=$(pgrep --env DISPLAY=:99 -r R,S,D -n -x 'xfdesktop|xfce4-panel') || continue
        manager=$(tr '\0' '\n' <"/proc/$pid/environ" | sed -n 's/^SESSION_MANAGER=//p')
        [ -n "$manager" ] || continue
        sleep 1
        pgrep --env DISPLAY=:99 -r R,S,D -x xfwm4 >/dev/null && exit 0
        pgrep --env DISPLAY=:99 -r R,S,D -x xfce4-session >/dev/null || exit 0
        export SESSION_MANAGER="$manager"
        exec xfwm4 --compositor=off
    done
) &
exec startxfce4
