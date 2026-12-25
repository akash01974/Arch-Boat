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
