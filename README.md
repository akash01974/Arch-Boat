# ArchBoat

ArchBoat manages a persistent Arch Linux Docker container whose GUI applications open natively on your Wayland/XWayland desktop (such as Hyprland on CachyOS) with PipeWire audio, Intel GPU by default, and on-demand NVIDIA PRIME offload—without a VM or RDP.

> **Security Notice:** ArchBoat is **not** a security sandbox. Access to the host `docker` socket (`docker` group membership) is equivalent to `root` access on the host. Shared folders, Wayland/X11 sockets, and PipeWire sockets are intentionally bridged for desktop integration.

## Features

- **Environment Readiness (`archboat doctor`):** Read-only checks for Docker Engine, `/dev/dri` Intel & NVIDIA (`nvidia-container-toolkit`), Wayland/XWayland (`XAUTHORITY` unset supported without `xhost +`), PipeWire Pulse socket, disk headroom, `graphical-session.target`, and unlabeled resource collisions.
- **Persistent Lifecycle & Rollback:** Separates `/home/dev` (`archboat-home` Docker volume) from the container rootfs, updates `wayland-sock` atomically without unnecessary recreation, gates any container recreation behind confirmation, and rolls back automatically on failure.
- **Graphics & Audio:** Intel GPU by default (`glxinfo -B`, `vulkaninfo`), NVIDIA PRIME wrapper (`prime <cmd>`), native Wayland + X11 windows, and PipeWire audio via ALSA/PulseAudio.
- **Package Management (`archboat pkg`):** Safe `pacman -Syu --needed` installs (never partial `-Sy <pkg>` upgrades), virtual-`provides`-aware AUR dependency checks, mandatory `PKGBUILD`/`.install` inspection before `makepkg -si`, and `packages.toml` manifest sync/restore.
- **Desktop Integration (`archboat app` & `archboat launch`):** Pure-Rust `.desktop` parser rejecting newline/NUL/control-char injection, non-symlink icon copying (`<= 5 MiB`), managed-only `.desktop` exports (`X-ArchBoat-Managed=true`), headless `launch` auto-starting stopped containers, and `notify-send` + `archboat.log` failure reporting.
- **Desktop GUI (`archboat-gui`):** Tauri 2 + Svelte 5 interface with zero background polling when closed/hidden.

## Prerequisites

- **Runtime:** `docker`, `webkit2gtk-4.1`, `gtk3`, `xdg-utils`, `libnotify`
- **Optional (NVIDIA PRIME):** `nvidia-container-toolkit` configured in `/etc/docker/daemon.json`
- **Build:** `rust`, `cargo`, `nodejs`, `npm`

## Quick Start (CLI)

```bash
# 1. Check host readiness (read-only)
archboat doctor

# 2. Build base image and create persistent container + archboat-home volume
archboat create

# 3. Open an interactive shell ([archboat] prompt) or run commands
archboat enter
archboat exec -- glxinfo -B
archboat exec --prime -- glxinfo -B

# 4. Install repo or reviewed AUR packages
archboat pkg search firefox
archboat pkg install galculator
archboat pkg install --aur yay-bin   # shows PKGBUILD and prompts [y/N]

# 5. Manage exported host menu entries and headless launches
archboat app list
archboat launch galculator

# 6. Stop / update / view logs
archboat stop
archboat update
archboat logs --lines 50
```

## Building & Installing the Arch Package

```bash
cd packaging
makepkg -f
# Review contents:
tar -tf archboat-*.pkg.tar.zst
# Install (optional, requires sudo):
# sudo pacman -U archboat-*.pkg.tar.zst
```

## Troubleshooting

- **Wayland or X11 app fails to open:** Run `archboat doctor` and check `archboat logs`. If your host compositor restarted and rotated `WAYLAND_DISPLAY`, run `archboat start --restart-if-stale` to re-anchor `wayland-sock`.
- **NVIDIA `prime` falls back to Intel:** Verify `nvidia-container-toolkit` is installed and `/etc/docker/daemon.json` registers the `nvidia` runtime, then run `archboat doctor`.
- **Headless menu launch fails silently:** Check `~/.local/share/archboat/logs/archboat.log` or run `archboat logs`.

## Complete Uninstall (Label-Safe, No `docker prune`)

> **Warning:** Never run `docker prune` or `docker system prune`—that can delete unrelated containers, images, or volumes (such as WinBoat). Use only targeted ArchBoat commands below.

```bash
# 1. Disable autostart if enabled
archboat autostart disable || true
rm -f ~/.config/systemd/user/archboat-container.service

# 2. Remove managed host .desktop entries (only those with X-ArchBoat-Managed=true) and icons
grep -l '^X-ArchBoat-Managed=true$' ~/.local/share/applications/archboat-*.desktop 2>/dev/null | xargs -r rm -f
rm -rf ~/.local/share/archboat ~/.config/archboat

# 3. Stop and remove ArchBoat-labeled Docker containers, snapshots, and image
docker ps -aq --filter 'label=archboat.managed=true' | xargs -r docker rm -f
docker images -q --filter 'label=archboat.managed=true' | xargs -r docker rmi

# 4. (DESTRUCTIVE) Permanently erase /home/dev ONLY if you want to delete your persistent home data:
# docker volume rm archboat-home

# 5. If installed via pacman:
# sudo pacman -Rns archboat
```
