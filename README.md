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

## Hardened Rough-Use Mode (`archboat sandbox`)

ArchBoat supports two operating modes:
- **Normal Mode (default):** Persistent container, optional `shared_folders`, standard Docker capabilities, bridge networking.
- **Hardened Mode:** Designed for rough use, running already-installed untrusted apps/scripts, and disposable resets:
  - Explicit non-root `--user <uid>:<gid>`, `--cap-drop ALL`, `--security-opt no-new-privileges:true`, Docker seccomp (`builtin`), and AppArmor when supported by the host kernel.
  - Host filesystem inaccessible (`shared_folders` disabled; `docker.sock` and host home never mounted).
  - Read-only root filesystem (`--read-only`) by default with writable `tmpfs` (`/tmp`, `/var/tmp`, `/run`, `/tmp/runtime`) and persistent `/home/dev`.
  - Configurable resource limits (`--memory 4g`, `--cpus 2`, `--pids-limit 256` by default) and network isolation (`--network none` by default).
  - Package/AUR/desktop installation and in-place `pacman` updates are blocked in Hardened Mode because of `--read-only` and `no-new-privileges`; install packages or the desktop in Normal/Isolated mode first (or snapshot), then switch to Hardened Mode.
  - Preserves Wayland, XWayland (without `xhost +`), PipeWire audio, Intel GPU, and NVIDIA `prime` offload.

```bash
archboat sandbox status
archboat sandbox enable
archboat sandbox network disable   # or enable
archboat sandbox limits --memory 4g --cpus 2 --pids 256 --readonly true
archboat sandbox snapshot create clean-base
archboat sandbox snapshot list
archboat sandbox snapshot restore clean-base
archboat sandbox reset             # resets rootfs from base image, preserves /home/dev
archboat sandbox disable           # returns to Normal Mode
```

> **Threat Model & Known Limitations:** Docker container isolation reduces accidental host damage and blocks direct host filesystem/network access in Hardened Mode, **but it is not a VM or full security boundary**. Kernel vulnerabilities, container runtime bugs, and shared desktop sockets (Wayland, X11/XWayland, PipeWire, `/dev/dri`, NVIDIA device nodes) increase the host attack surface. Never run `archboat` if you require VM-grade isolation against hostile kernel/GUI exploits.

## Private desktop sessions

Select a preset before installing. XFCE is the default. The other X11 choices
are i3, bspwm, openbox, awesome and fluxbox. Sway uses software rendering.
Hyprland starts under virtual KWin and streams a dedicated headless
output through WayVNC. It needs a compatible GPU render node.
In Isolated mode, the explicit `--render-node` option grants the container
access to `/dev/dri/renderD128`. This increases access to the GPU driver.
Both Wayland sessions use wayvnc over a private Unix socket. Desktop configs
live under `/home/dev/.config` on the persistent Docker volume.

Press **F11** for fullscreen. Move the pointer to the top center or press
**F8** to reveal the floating toolbar. Move away or press **F8** to hide it.
**Ctrl+Shift+Esc** releases input and reveals the controls. For sharp text,
select a resolution matching your display. The viewer requests lossless
video encodings. Choose **100% (1:1)** to scroll a large desktop without
shrinking text, or **Fit window** to show the entire desktop.

In the connected desktop toolbar, open **Clipboard** for one-time text transfers.
**Share text both ways** also sends the current host clipboard and subsequent
text copies while the viewer is focused. This can include passwords. Sharing
starts off and resets on disconnect. Transfers are limited to 1 MiB of text.

Midnight Harbor is bundled offline. When a preset starts, ArchBoat copies
the wallpaper to `/home/dev/.local/share/backgrounds/archboat-harbor.png`
inside the guest. XFCE keeps your existing wallpaper selection. Other
presets use `feh` (X11) or `swaybg` (Wayland) when available. Run
`archboat desktop install` to add missing helpers to an older preset.
Custom sessions manage their own backgrounds.

```sh
archboat desktop stop
archboat desktop wm sway
# Or choose one of the following instead
# archboat desktop wm hyprland --render-node
# archboat desktop wm custom --packages openbox,xterm -- openbox-session
archboat start --restart-if-stale
archboat desktop install
archboat desktop start
```

Confirm recreation when prompted after installing the desktop. In the GUI,
use Settings → Apply & Recreate after changing mounts. Stop a running session
before changing window managers. Switching presets preserves dotfiles.

### XFCE4 example

- **Architecture:** Runs TigerVNC (`Xvnc :99`) + `dbus-run-session startxfce4` inside the container over a private Unix domain socket (`/tmp/runtime/desktop/vnc.sock`, permissions `0600` inside a `0700` host directory) bridged through a Tauri 2 IPC `Channel` to `@novnc/novnc` in `archboat-gui`—with zero host TCP/VNC ports exposed.
- **Modularity & Manifest:** Desktop packages (`tigervnc`, `xfce4-session`, `xfwm4`, `xfce4-panel`, `xfdesktop`, `xfce4-settings`, `xfce4-terminal`, `thunar`, `noto-fonts`, `xclip`, `xorg-xrandr`, `socat`, `dbus`, `adwaita-icon-theme`) are tracked separately in `~/.config/archboat/desktop-packages.toml` so base container installs remain minimal and desktop mode can be installed, restored, or uninstalled independently.
- **GPU, Audio & Hardened Mode:** Uses Intel GPU by default with optional NVIDIA `prime` offload (`/usr/local/bin/prime`), and routes PipeWire audio via `PULSE_SERVER=unix:/tmp/runtime/pulse-dir/native`. Once installed in Normal/Isolated mode (or baked into a snapshot), the desktop runtime works in Hardened Mode (`--cap-drop ALL`, `--read-only`, `--network none`) because `Xvnc` and `vnc.sock` live in writable `/tmp/runtime/desktop` and communicate over Unix sockets without network access.

```bash
archboat desktop install              # install XFCE4 + TigerVNC and write desktop-packages.toml
archboat desktop start                # start Xvnc :99 + XFCE4
archboat desktop status               # check install, runtime, socket, GPU renderer, and audio
archboat desktop resolution           # show configured resolution
archboat desktop resolution 1920x1080 # validate (640..=7680 x 480..=4320) and apply live via xrandr
archboat desktop open                 # launch archboat-gui --desktop
archboat desktop restart              # restart Xvnc + XFCE4
archboat desktop stop                 # stop session and clean up locks/sockets
archboat desktop uninstall            # disable desktop mode and remove desktop-packages.toml
```

- **Troubleshooting (Desktop Mode):**
  - **Stale Xvfb/Xvnc lock or socket:** `archboat desktop start` and `archboat desktop stop` automatically clear stale `/tmp/.X99-lock`, `/tmp/.X11-unix/X99`, and `vnc.sock`. If the session still fails to bind, run `archboat desktop restart` or check `archboat logs`.
  - **Resolution resize:** Run `archboat desktop resolution <W>x<H>` (the viewer scales locally by default); `xrandr --fb <W>x<H>` updates running sessions live.
  - **Viewer reconnect:** If `archboat-gui --desktop` disconnects after a container or session restart, verify `archboat desktop status` shows `socket_ready` and reconnect from the GUI or re-run `archboat desktop open`.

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

## Writable isolation and networking

Run `archboat sandbox isolate` to save the Isolated preset. Apply it with
`archboat start --restart-if-stale` (closes running programs) or use
`archboat create` for a new container. The writable layer supports sudo and
pacman. Isolated mode skips shared folders, host display and audio sockets,
and GPU devices by default. It keeps the configured Docker home volume and installed
software across ordinary reconciliation. Use a separate container and volume
for untrusted work. Switching back to Normal gives programs and dotfiles in
that environment access to Normal mode integrations. Docker shares the host
kernel. ArchBoat still writes its own configuration, logs and socket directories.

Choose `archboat sandbox network disable` for offline use, `proxy` for
filtered HTTP(S), or `enable` for the managed bridge. Apply the change as
above. Bridge permits LAN access. The proxy uses Docker network none with
a read-only socket mount, checks resolved addresses and rejects private and
loopback destinations. It cannot distinguish a publicly addressed local
service from an internet service. Tools must honor HTTP proxy settings.
Keep the GUI open after starting the container or run `archboat sandbox proxy`
in a terminal for ongoing desktop internet access. CLI package operations
start the listener for their duration. Older images need socat or Python 3.

## Launcher and setup

Applications scans system, local, user and Flatpak export directories in the
container. Sort by usage or name. Add a shortcut for an executable without a
desktop entry. Arguments are passed directly, so shell operators are literal.
Usage and shortcuts are stored in the ArchBoat data directory in
`launcher-state.json`. In Isolated mode, start the private desktop before
launching a graphical app.

Setup streams Docker build output. The progress bar shows setup stages.
Saving settings does not interrupt a running session. Apply & Recreate
uses a snapshot when a container needs rebuilding. Review sensitive folder
warnings before enabling access.
