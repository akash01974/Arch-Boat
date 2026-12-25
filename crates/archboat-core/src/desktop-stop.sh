private_pids() {
    xclients 'xfce4-session|xfwm4|vncconfig|i3|bspwm|sxhkd|openbox|awesome|fluxbox' || true
    live --env ARCHBOAT_CUSTOM_DESKTOP=1 || true
    live -f 'swaybg -i /home/dev/\.local/share/backgrounds/archboat-harbor\.png' || true
    hypr || true
    sway_pid || true
    wayvnc || true
    xvnc || true
}

pids=$(private_pids)
if [ -n "$pids" ]; then
    # Signal the original private processes. A concurrent launch must not be
    # picked up by the escalation below.
    kill -TERM $pids 2>/dev/null || true
    any_alive() {
        for pid in $pids; do
            if kill -0 "$pid" 2>/dev/null; then return 0; fi
        done
        return 1
    }
    i=0
    while [ "$i" -lt 30 ] && any_alive; do
        sleep .1
        i=$((i+1))
    done
    if [ "$i" -eq 30 ]; then
        for pid in $(private_pids); do
            if printf '%s\n' "$pids" | grep -Fxq "$pid"; then kill -KILL "$pid" 2>/dev/null || true; fi
        done
        sleep .1
    fi
fi
if [ -n "$(private_pids)" ]; then
    echo "A private desktop process is still running." >&2
    exit 1
fi
if private_x99; then clear_x99; fi
rm -f /tmp/runtime/desktop/vnc.sock
