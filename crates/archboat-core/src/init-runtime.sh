# This runs as root inside the managed guest. Never chmod a legacy host bind.
set -eu
for dir in /tmp/.X11-unix /tmp/.ICE-unix; do
    if [ -L "$dir" ] || awk -v dir="$dir" '$5==dir {found=1} END {exit !found}' /proc/self/mountinfo; then
        echo "Unsafe legacy display directory $dir. Recreate this container before starting a desktop." >&2
        exit 1
    fi
    if [ ! -d "$dir" ]; then
        mkdir -m 1777 "$dir"
    elif [ "$(stat -c %u "$dir")" = 0 ] && [ "$(stat -c %a "$dir")" != 1777 ]; then
        chmod 1777 "$dir"
    fi
done

# A dangling /var/lib/dbus/machine-id symlink is common in snapshots. Check
# the target directly. A read-only root has a separate, persistent ID bind.
if [ ! -f /etc/machine-id ] || [ -L /etc/machine-id ] ||
   ! grep -Eq '^[0-9a-f]{32}$' /etc/machine-id || grep -qx '00000000000000000000000000000000' /etc/machine-id; then
    tmp=$(mktemp /etc/.archboat-id.XXXXXX)
    trap 'rm -f "$tmp"' EXIT
    tr -d '-' </proc/sys/kernel/random/uuid >"$tmp"
    chmod 0444 "$tmp"
    mv -Tf "$tmp" /etc/machine-id
fi
