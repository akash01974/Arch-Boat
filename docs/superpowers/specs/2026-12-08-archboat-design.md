# ArchBoat Design Document

**Date:** 2026-12-08  
**Project Root:** `/home/akash/Projects/Arch-Boat`  
**Reference Script:** `archboat.sh` (copied into repository root; kept unchanged as reference)

---

## 1. Intent & Why

ArchBoat is a WinBoat-like desktop manager for running a persistent Arch Linux environment inside a Docker container whose GUI applications open as native windows on the host desktop—without a VM, without RDP/VNC, and without exposing the host home directory.

It targets CachyOS (Arch-based) with hybrid Intel + NVIDIA graphics on Wayland/XWayland, starting from the proven conventions in `archboat.sh` and growing into a safe, persistent, GUI-managed workspace backed by a shared Rust core library.

---

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
1. **Shared Rust Core (`archboat-core`):** Single source of truth used identically by the CLI (`archboat`) and the Tauri 2 + Svelte GUI (`archboat-gui`).
2. **Environment Diagnostics (`doctor`):** Read-only detection of Docker Engine, NVIDIA Container Toolkit & GPU nodes, Wayland/XWayland/X11 session, PipeWire PulseAudio socket, and disk space with exact actionable fixes.
3. **Persistent Lifecycle:** `create`, `start`, `stop`, `enter`, `exec`, `status`, `update`, and `destroy` where the `archboat-home` volume (`/home/dev`) survives `destroy` + `create`.
4. **Reboot-Proof Native Graphics & Audio:** Wayland + XWayland/X11 + PipeWire (via Pulse socket), defaulting to Intel iGPU (`glxinfo -B`) and opting into NVIDIA dGPU via `prime` (`prime glxinfo -B`), surviving host reboots.
5. **Managed Packages + Reviewed AUR:** `pacman` search/install/remove plus single-package AUR installation that always displays `PKGBUILD` (and `.install` script if present) for explicit user review before `makepkg`, synced to a package manifest for container rebuild/restore.
6. **Desktop Integration:** Export sanitized `.desktop` entries prefixed `archboat-` with safely copied icons so apps launch directly from the host launcher even when the container is stopped, log failures and notify via desktop notification when launched without a terminal, and remove only ArchBoat-managed entries on uninstall.
7. **Lightweight GUI & Packaging:** Tauri 2 + Svelte 5 setup wizard, container controls, app grid (with per-app `prime` toggle), package manager, live CPU/RAM/disk stats (polled only while the GUI is open), logs, settings, and an Arch `PKGBUILD` + `README.md` with clean uninstall instructions.

### Non-Goals
- Running full systemd/init inside the container (`--init` + `sleep infinity` PID 1 model from `archboat.sh` is used).
- Supporting Windows VMs, RDP/VNC streaming, or non-Docker container runtimes (Podman).
- Recursive transitive AUR dependency solving (handled incrementally one AUR package at a time per Decision `4A`).
- Acting as a security sandbox or isolating malicious software.

### Anti-Goals
- **No `--privileged`, no `--pid=host`, no `/var/run/docker.sock` mount inside the container.**
- **No mounting host `/`, `$HOME`, any ancestor of `$HOME`, `/run`, or the Docker socket.** Only explicit validated user-chosen folders are mounted.
- **No `docker prune` commands of any kind** (`system prune`, `container prune`, `image prune`, `volume prune`, `builder prune`, `network prune`). Existing non-ArchBoat resources (such as the `WinBoat` container and image) must remain completely untouched.
- **No deleting any Docker container, image, or volume without verifying its `archboat.managed=true` label** (including test resources and volumes whose name matches config), and never deleting `archboat-home` without explicit user confirmation. Existing unlabeled resources matching configured ArchBoat names are reported to the user for manual choice rather than silently deleted or overwritten.
- **No `xhost +` or weakening X11 host access control.**
- **No shell-string construction from untrusted input** (package names, `.desktop` `Exec`/`Name`/`Icon` fields, `app-id`, file paths).
- **No background polling daemon when the GUI is closed** and **no container autostart at boot** unless explicitly enabled by the user.

---

## 3. Target System, Verified Host Baseline & Disk Budget

Observed baseline on the target machine:
- **OS / Kernel:** CachyOS, `7.3.7-2-cachyos`
- **CPU / RAM:** Intel i5-11400H (6c/12t), ~15.34 GiB RAM + 15 GB zram
- **GPUs:**
  - Intel UHD iGPU (`pci-0000:00:02.0` -> `/dev/dri/card1`, `/dev/dri/renderD128`)
  - NVIDIA RTX 3050 Laptop 4 GB (`pci-0000:01:00.0` -> `/dev/dri/card0`, `/dev/dri/renderD129`, driver `620.85.02`)
  - Note: `card1` is Intel and `card0` is NVIDIA; code must not hardcode `card0` as Intel.
- **Session / Display:** `XDG_SESSION_TYPE=wayland`, `XDG_CURRENT_DESKTOP=Hyprland`, `WAYLAND_DISPLAY=wayland-1`, `DISPLAY=:1` (rootless XWayland), `XAUTHORITY` unset. Verified `systemctl --user is-active graphical-session.target` is `active` (`hyprland-session.target` declares `BindsTo=graphical-session.target`).
- **Audio:** PipeWire `1.6.12` via PulseAudio compatibility socket at `$XDG_RUNTIME_DIR/pulse/native`.
- **Notifications & Desktop Utils:** `notify-send` (`libnotify 0.8.9`), `librsvg`, `xdg-utils`, `desktop-file-validate`, `update-desktop-database` installed.
- **Docker & Host Tooling:** `docker 29.10.1` (`akash` in `docker` group, `overlayfs` driver); `nvidia-container-toolkit` **not yet installed** (`/etc/docker/daemon.json` absent); `rustc 1.99.1`, `cargo 1.99.1`, `node v26.14.0`, `npm 12.2.3`, `webkit2gtk-4.1 2.54.4` installed.
- **Disk:** Root/Home Btrfs partition (`/dev/nvme0n1p2`, `473G` total) had ~36 GiB free at project kickoff and currently shows `49G` (`48.59 GiB`) free.

### 3.1 Disk Usage Budget & 10 GB Free-Space Gate
Because host `/` and `/var/lib/docker` share a tight 473 GB NVMe (~36–49 GB free), ArchBoat tracks disk usage explicitly and checks live free space (`statvfs`) before every `docker pull`, `docker build`, image rebuild, or package install:
- **Hard Guardrail:** Before any image pull, build, or large update, compute `projected_free = current_free - estimated_delta`. If `projected_free < 10 GiB` (or current free < 10 GiB), stop and prompt the user for confirmation before continuing.
- **Component Estimates:**
  - `archlinux:latest` base + `archboat:latest` build (base-devel, mesa, vulkan-intel, fonts, utils): **~1.2 – 1.8 GB** (plus temporary build layer overhead **~0.5 GB**, minimized by clearing `/var/cache/pacman/pkg/*` in the `Dockerfile` `RUN` layer).
  - Container `pacman` cache & runtime package additions (Milestone 3–5 test apps + AUR build cache): **~0.5 – 1.5 GB** (bounded by pruning old cached tarballs inside `/var/cache/pacman/pkg` or `/home/dev/.cache/archboat/aur` inside the container, never via `docker prune`).
  - `archboat-home` volume initial baseline + test app config/cache: **~0.2 – 1.0 GB**.
  - Rust workspace `target/` (debug + release + test binaries) + `gui/node_modules` + Svelte/Vite bundle + Tauri build artifacts: **~2.5 – 4.0 GB**.
  - Host `nvidia-container-toolkit` package (Milestone 3): **~15 – 25 MB**.
  - **Estimated Cumulative Project Footprint (Milestones 1–7):** **~4.5 – 8.3 GB** total (~28–40+ GB remaining free).

---

## 4. Approaches Considered & Architectural Decisions

### Chosen Approach: Direct `docker` CLI + Directory Socket Mounts + Pre-Start Session Reconciliation
`archboat-core` invokes the host `docker` binary using `std::process::Command` with explicit `.arg(...)` vectors (zero shell interpolation), matching `archboat.sh`'s exact container flags while making display/audio mounts reboot-resilient:
- **Directory mounts where safe:** `/tmp/.X11-unix:/tmp/.X11-unix`, `$XDG_RUNTIME_DIR/pulse:/tmp/runtime/pulse-dir` (`PULSE_SERVER=unix:/tmp/runtime/pulse-dir/native`), and `~/.local/share/archboat/x:/tmp/xauth:ro`. Because these are directories, PipeWire and XWayland restarts across reboots work automatically without stale file inodes.
- **Wayland socket safety & reconciliation:** Because `WAYLAND_DISPLAY` (`wayland-1` vs `wayland-0`) can vary across sessions, Milestone 2 tests empirically whether a stable host symlink (`~/.local/share/archboat/wayland-sock` -> `$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY`, or `$XDG_RUNTIME_DIR/archboat/wayland-0` hardlink) works across `docker start` without container recreation. If Docker bind-mounting cannot transparently follow symlink updates or if `/dev/dri` group IDs, GPU runtime availability, or mounted folder config changed, ArchBoat reconciles safely: it commits the container's writable layer (`docker commit`) into a labeled snapshot image, renames the old container out of the way (`<name>-prev-<ts>`), creates and starts the replacement container against `archboat-home`, verifies the new container starts cleanly, and **only then** deletes `<name>-prev-<ts>` (rolling back on failure) and prunes obsolete snapshot images (Section 4.1).

### Alternatives Rejected
1. **Persistent Host Runtime Dir + `SCM_RIGHTS` Socket Proxy:** Avoids container recreation if `WAYLAND_DISPLAY` changes across boots, at the cost of a long-lived background proxy process passing Wayland `dmabuf`/`memfd` file descriptors, violating simplicity and zero-daemon preferences.
2. **In-Process Docker API Client (`bollard`):** Adds heavy async HTTP/tarball machinery over `/var/run/docker.sock` without simplifying interactive PTY `enter` or streaming `docker build` output compared to `docker` CLI argument arrays.

### 4.1 Snapshot Layer Bounding & Universal Resource Labeling
1. **Universal Labeling:** Every resource created by ArchBoat carries strict identifying labels:
   - Docker images (`Dockerfile` `LABEL` and `docker commit --change "LABEL ..."`):
     - `archboat.managed=true`
     - `archboat.role=base|snapshot|test-base|test-snapshot`
     - `archboat.instance=<container_name>`
     - `archboat.created_at=<rfc3339>`
   - Docker containers (`docker run --label ...`):
     - `archboat.managed=true`
     - `archboat.role=runtime|test`
     - `archboat.instance=<container_name>`
     - `archboat.wayland_src=<path|none>`, `archboat.dri_gids=<csv>`, `archboat.gpu_mode=nvidia|intel-only`, `archboat.config_hash=<sha256>`
   - Docker volumes (`docker volume create --label ...`):
     - `archboat.managed=true`
     - `archboat.role=home|test`
     - `archboat.instance=<volume_name>`
   - Host `.desktop` entries: `X-ArchBoat-Managed=true`, `X-ArchBoat-AppId=<app-id>`.
2. **Pre-Delete Label Verification & Unlabeled Resource Guard:** Before removing any container, image, volume, or `.desktop` file (in production commands AND integration tests), ArchBoat runs `docker inspect` (or reads the `.desktop` file) and **aborts immediately** unless `archboat.managed == "true"` (and for test teardown, `archboat.role` is a `test*` role matching `archboat.instance`). Even if a volume's name equals `config.home_volume`, ArchBoat **never deletes an unlabeled volume**. Whenever ArchBoat detects an existing unlabeled container, image, or volume matching a configured ArchBoat resource name, it stops, warns the user explicitly, and asks how to handle it rather than overwriting or deleting it.
3. **Bounded Snapshot Retention & Flattening:** To prevent repeated `docker commit` operations from piling up layers and consuming disk space:
   - Reconciliation commits into a tagged snapshot `archboat-snapshot:<unix-ts>` labeled `archboat.managed=true`, `archboat.role=snapshot`, `archboat.instance=<name>`.
   - **Zero-loss replacement order:** Stop old container -> commit snapshot -> `docker rename <name> <name>-prev-<ts>` -> create & start new `<name>` -> verify `<name>` is running -> only then delete `<name>-prev-<ts>` (if the new container fails to start, remove the failed container and rename `<name>-prev-<ts>` back to `<name>`).
   - **Instance-scoped snapshot cleanup:** ArchBoat filters snapshots on ALL three labels (`archboat.managed=true`, `archboat.role=snapshot`, AND `archboat.instance=<name>` — or `archboat.role=test-snapshot` + `archboat.instance=<test_name>` for tests), retaining at most `max_snapshots = 1` rollback snapshot and removing older matching snapshots via explicit `docker rmi <image_id>`.
   - **Hard layer cap & flattening:** Milestone 2 measures actual layer count (`RootFS.Layers`) and disk delta over repeated commits. ArchBoat enforces a hard cap (`max_commit_layers = 8` commit layers above base image); on reaching the cap, it warns and flattens/rebuilds cleanly via `update --rebuild-image` (rebuilding from `archlinux:latest` + synced `packages.toml` + existing `archboat-home` volume, eliminating stacked commit layers and removing superseded `archboat.role=snapshot` images for that `archboat.instance`).
   - `docker * prune` is **never** executed anywhere.

### 4.2 Design Decisions (`1A, 2A, 3A, 4A`)
- **Decision `1A` — Intel-Only Fallback + NVIDIA Warning:** When NVIDIA hardware is present without `nvidia-container-toolkit`, `doctor` reports `Warn` (not `Fail`), and `create` runs in `intel-only` mode (omitting `--gpus all` and `NVIDIA_DRIVER_CAPABILITIES=all`). Installing and configuring `nvidia-container-toolkit` later automatically triggers reconciliation to `nvidia` mode (`--gpus all`). However, **Milestone 3 cannot pass without `nvidia-container-toolkit`**, as `prime glxinfo -B` requires the NVIDIA container runtime.
- **Decision `2A` — `packages.toml` Restore Policy:** `create` and `update --rebuild-image` automatically restore `pacman` packages listed in `packages.toml`, while `aur` packages (and `update --aur`) are never built unattended—CLI prompts per `PKGBUILD` and GUI displays a review queue before running `makepkg`.
- **Decision `3A` — Package-Owned Auto-Export with Persistent Opt-Out:** Installing a package via `archboat pkg install` inspects its shipped `.desktop` files (`pacman -Ql`) and auto-exports them unless listed in `unexported_apps` in `config.toml`. Base system helper `.desktop` files (e.g., `xterm`, `qv4l2`) are not auto-exported unless explicitly requested via `app export` or the GUI Apps Grid toggle.
- **Decision `4A` — Single-Package AUR:** AUR install fetches a single AUR repo (`<pkg>.git`), displays `PKGBUILD` and `.install` for review, and runs `makepkg -si`. Official dependencies resolve via `pacman`; if an AUR dependency is missing, ArchBoat detects and reports the required AUR dependency for the user to review and install first.

---

## 5. Architecture & Module Design

### 5.1 Workspace Layout
- `Cargo.toml` — Cargo workspace:
  - `crates/archboat-core` — Pure library (`archboat_core`) with all logic, data models, command builders, parsers, logging, and error types.
  - `crates/archboat-cli` — Binary `archboat` (clap CLI) wrapping `archboat_core`.
  - `src-tauri` — Tauri 2 desktop backend exposing `archboat_core` commands to Svelte.
- `gui/` — Svelte 5 + Vite + TypeScript frontend.
- `packaging/` — `PKGBUILD` + desktop/icon assets.
- `README.md` — Documentation, security notice, and full uninstall steps.

### 5.2 Configuration, State, and Manifest Files
All paths resolve via XDG base directories (`$XDG_CONFIG_HOME` -> `~/.config`, `$XDG_DATA_HOME` -> `~/.local/share`):
1. **`~/.config/archboat/config.toml`:**
   - `container_name`: string (default `"archboat"`)
   - `image_name`: string (default `"archboat:latest"`)
   - `home_volume`: string (default `"archboat-home"`)
   - `memory_limit`: string (default `"10g"`)
   - `shm_size`: string (default `"2g"`)
   - `cpus`: optional float/count (default `None` = all host CPU threads available)
   - `autostart`: bool (default `false`)
   - `max_snapshots`: usize (default `1`)
   - `shared_folders`: list of `{ host_path, container_path, read_only }` (default `[]`)
   - `prime_apps`: map of `app_id -> bool`
   - `exported_apps`: list of manually exported `app_id`s
   - `unexported_apps`: list of opted-out `app_id`s (`3A`)
2. **Shared Folder Canonicalization & Security Validation (`archboat_core::config`):**
   - On validation, resolve `host_path` via `std::fs::canonicalize` (resolving all symlinks and `..` before checking rules; nonexistent paths are rejected cleanly).
   - **Hard Rejections:**
     - `/`
     - `$HOME` itself **and every parent/ancestor directory of `$HOME`** (e.g., `/home`)
     - `/run` and any path beneath `/run` (including `/var/run` since `/var/run -> /run`, `$XDG_RUNTIME_DIR`, `/run/docker.sock`)
     - The active Docker socket path (`$DOCKER_HOST` unix path, `/var/run/docker.sock`, `/run/docker.sock`)
     - System directories (`/etc`, `/proc`, `/sys`, `/dev`, `/var/lib/docker`, `/boot`, `/root`, `/usr`, `/bin`, `/sbin`, `/lib`, `/lib64`)
     - Container target paths that overwrite critical system/runtime paths (`/`, `/etc`, `/usr`, `/bin`, `/lib`, `/tmp/runtime`, `/tmp/xauth`, `/home/dev` root itself).
   - **Sensitive Directory Warnings:** Canonical paths matching or inside `~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.kube`, `~/.password-store`, `~/.local/share/keyrings`, `~/.config/archboat` trigger an explicit security warning requiring confirmation in CLI/GUI.
3. **`~/.config/archboat/packages.toml`:**
   - `pacman`: sorted list of explicitly installed repo package names
   - `aur`: sorted list of installed AUR package names
4. **`~/.local/share/archboat/`:**
   - `x/auth` — refreshed `XAUTHORITY` copy (`0600`) when `$XAUTHORITY` is set and exists
   - `icons/` — safely extracted icons (`<app-id>.png|svg|xpm`)
   - `logs/archboat.log` — bounded rotating action/launch/build log (max 1 MiB, keeps 1 rotated `.1` backup)

### 5.3 Milestone 1 — Environment Diagnostics (`archboat doctor`)
`archboat_core::doctor::run_checks()` is **100% read-only** (never edits host files, never runs `sudo`, never pulls/builds images) and returns `DoctorReport { checks: Vec<CheckResult>, summary }` (`Pass`, `Warn`, `Fail`, message, optional suggested fix):
- **Docker Engine:** `docker --version`, `docker info` (daemon reachable + user socket access without `sudo`), plus security reminder (`docker` group membership is root-equivalent).
- **GPU & NVIDIA Container Toolkit (`1A` + Change 9):** Checks `nvidia-ctk` binary, `docker info` runtimes / `/etc/docker/daemon.json` (`nvidia` runtime registered), `/dev/nvidia0` / `nvidia-smi`, and `/dev/dri` node enumeration identifying PCI device -> `card*`/`renderD*` and group IDs (`video`, `render`). If an NVIDIA GPU exists without `nvidia-container-toolkit`, emits **`Warn`** (explaining Intel-only fallback is active, Milestone 3 `prime` requires it, and listing exact `sudo pacman -S nvidia-container-toolkit`, `sudo nvidia-ctk runtime configure --runtime=docker`, `sudo systemctl restart docker` commands).
- **Display & Session:** Detects `$XDG_SESSION_TYPE` (plus `loginctl` fallback), `$XDG_CURRENT_DESKTOP`, `$WAYLAND_DISPLAY` + `$XDG_RUNTIME_DIR/<wayland>` socket, `$DISPLAY` + `/tmp/.X11-unix/X<n>`, `$XAUTHORITY` (treating unset `XAUTHORITY` under rootless XWayland such as Hyprland as valid `Pass`/informational, never advising `xhost +`), and `systemctl --user is-active graphical-session.target` (reporting whether `graphical-session.target` is active for autostart readiness).
- **Existing Resource Safety Check:** Inspects configured `container_name`, `image_name`, and `home_volume` (read-only) and warns if any existing matching resource lacks `archboat.managed=true`.
- **Audio:** Checks `$XDG_RUNTIME_DIR/pulse/native` socket and `pactl info` (detecting PipeWire Pulse server).
- **Disk Space:** Checks available space on Docker Root Dir (`/`) and `$HOME` via `statvfs`: `Warn` below 15 GiB, `Fail` below 5 GiB, displaying exact free GiB and percentage used.

### 5.4 Milestone 2 — Container Lifecycle & Autostart
- **Container Image (`Dockerfile` adapted from `archboat.sh`):**
  - `FROM archlinux:latest` with `--build-arg UID=<uid> --build-arg GID=<gid>` and `LABEL archboat.managed=true archboat.role=base`
  - Base packages: `base-devel git sudo mesa vulkan-intel intel-media-driver vulkan-icd-loader libpulse alsa-plugins alsa-utils mesa-utils vulkan-tools noto-fonts xdg-utils`, recording the seed package set in `/etc/archboat-base-pkgs` and clearing `/var/cache/pacman/pkg/*` in the build layer to save ~400–600 MB.
  - Default GPU environment variables set directly via `Dockerfile` `ENV` (and shared non-shell launcher env, **not** only `/etc/profile.d`) so non-login `docker exec` / desktop menu launches inherit Intel defaults automatically.
  - User `dev` matching host `UID`/`GID`, `NOPASSWD: ALL` in `/etc/sudoers.d/dev`, `/tmp/runtime` (`0700` owned by `dev:dev`), `/usr/local/bin/prime` wrapper script.
- **Lifecycle Operations:**
  - `create`: checks for unlabeled collisions matching `container_name`/`image_name`/`home_volume` (stopping and asking the user if any unlabeled resource exists), performs pre-build/pull **10 GB free-space gate**, builds image if missing (or `--rebuild`), creates `home_volume` with `archboat.managed=true archboat.role=home archboat.instance=<vol>`, runs `docker run -d` with `--init`, `--restart no`, conditional `--gpus all -e NVIDIA_DRIVER_CAPABILITIES=all` (if `nvidia` runtime registered, else Intel-only per `1A`), `--device /dev/dri`, dynamic `--group-add` for `/dev/dri/*`, `--memory`, `--shm-size`, optional `--cpus`, `-v <home_volume>:/home/dev`, directory mounts for X11/Pulse/Xauth, Wayland socket mount (using stable symlink if Milestone 2 testing confirms Docker supports it cleanly, else reconciled mount), validated `shared_folders`, and all `archboat.*` labels. Restores `pacman` packages from `packages.toml` and notifies of any pending `aur` packages (`2A`).
  - `start` (and `start --wait-for-session`): validates/waits for live host sockets (preventing Docker from creating root-owned directories on missing socket paths), reconciles container mounts if needed using safe rename-before-replace (`docker commit` labeled snapshot -> `docker rename` old -> start new -> verify -> delete old; rolling back if new fails; pruning obsolete snapshots matching `archboat.managed=true && archboat.role=snapshot && archboat.instance=<name>`), and runs `docker start`.
  - `stop`: label-checked `docker stop <container>` (no-op if already stopped).
  - `enter`: runs `start`, refreshes `xauth` only if `$XAUTHORITY` is set and readable, runs interactive `docker exec -it` passing live `DISPLAY`, conditional `XAUTHORITY=/tmp/xauth/auth`, `WAYLAND_DISPLAY=wayland-0`, `PULSE_SERVER=unix:/tmp/runtime/pulse-dir/native`, `bash -l`.
  - `exec [--prime] [-- <cmd> [args...]]`: runs `start`, refreshes `xauth`, and executes `<cmd> [args...]` directly via the exact same non-shell `docker exec` environment and `/usr/local/bin/prime` wrapping path used by `archboat launch` (never `sh -c`).
  - `status`: inspects container state, uptime, GPU mode, volume existence, session drift, snapshot/layer count, unlabeled resource warnings, autostart unit state, and optional `docker stats --no-stream`.
  - `update`: checks disk space gate, syncs `packages.toml` from container `pacman -Qqen`/`pacman -Qqem` (`Fix 5`), runs `pacman -Syu --noconfirm` inside container (`--aur` shows `PKGBUILD` review queue before rebuilding AUR packages; `--rebuild-image` rebuilds clean base image from `archlinux:latest` to flatten stacked commit layers, restores `pacman` packages, queues `aur` reviews, and removes obsolete snapshot images for `archboat.instance=<name>`), then re-syncs exported `.desktop` entries.
  - `destroy`: checks `archboat.managed=true` label before removing container (leaving `home_volume` intact). Passing `--purge-home` strictly requires `archboat.managed == "true"` on the volume (never deleting an unlabeled volume even if its name matches `config.home_volume`) plus interactive/typed confirmation before removing `home_volume`.
- **Autostart Policy & Socket Readiness (Changes 7 & 8):**
  - Disabled by default (`--restart no`).
  - Verified on target machine: `hyprland-session.target` binds to `graphical-session.target` (`systemctl --user is-active graphical-session.target` is `active`).
  - Enabling autostart installs `~/.config/systemd/user/archboat-container.service`:
    - `[Unit]`: `After=graphical-session.target pipewire-pulse.service`, `PartOf=graphical-session.target`
    - `[Service]`: `Type=oneshot`, `RemainAfterExit=yes`, `ExecStart=<archboat-bin> start --wait-for-session`, `ExecStop=<archboat-bin> stop`
    - `[Install]`: `WantedBy=graphical-session.target`
  - `start --wait-for-session` resolves live `WAYLAND_DISPLAY` / `DISPLAY` (checking process env and `systemctl --user show-environment` / `$XDG_RUNTIME_DIR/wayland-*` sockets) and waits up to 30 seconds (250 ms poll only during startup) until both the Hyprland Wayland socket AND `$XDG_RUNTIME_DIR/pulse/native` exist before invoking `docker start`. If sockets never appear, logs the timeout and exits non-zero without touching Docker.

### 5.5 Milestone 3 — Graphics & Audio Details
- **Hard Requirement for Milestone 3 (Change 9) & Safe `daemon.json` Undo:** Although Milestone 1 & 2 work in Intel-only mode (`1A`), **Milestone 3 requires user-approved `sudo` installation/configuration of `nvidia-container-toolkit`** so `prime glxinfo -B` executes on NVIDIA hardware. Before running `nvidia-ctk runtime configure --runtime=docker`, back up any pre-existing `/etc/docker/daemon.json` (e.g. `daemon.json.pre-archboat.bak`); undo restores that backup (or removes only the `runtimes.nvidia` entry ArchBoat added, removing `daemon.json` only if it did not exist prior to ArchBoat).
- **Default Intel + Opt-in NVIDIA (Container `ENV` + `exec`/`launch` Parity):**
  - Default Intel GPU environment pins (`__GLX_VENDOR_LIBRARY_NAME=mesa`, and Intel Vulkan ICD pin if needed when NVIDIA ICDs are mounted) live in the container's `Dockerfile` `ENV` and shared `archboat exec`/`archboat launch` execution environment—**not** only in `/etc/profile.d`—so non-shell desktop menu launches inherit Intel defaults reliably. `/usr/local/bin/prime` overrides those vars cleanly for NVIDIA offload (`__NV_PRIME_RENDER_OFFLOAD=1 __GLX_VENDOR_LIBRARY_NAME=nvidia __VK_LAYER_NV_optimus=NVIDIA_only`, unsetting Intel ICD pins).
  - Milestone 3 verifies `glxinfo -B` and `prime glxinfo -B` through the **exact same `archboat exec` non-shell path** that desktop menu launches (`archboat launch`) use.
- **X11 Testing with `XAUTHORITY` Unset & No `xhost +` (Change 8):**
  - On Hyprland (`DISPLAY=:1`, `XAUTHORITY` unset), ArchBoat never calls `xhost +`, skips copying `$XAUTHORITY`, and omits `-e XAUTHORITY=...` on `docker exec`.
  - Milestone 3 verifies `glxinfo -B` (Intel), `prime glxinfo -B` (NVIDIA), a real windowed X11 app (e.g., `glxgears` / `xeyes`), a Wayland-native client, and audio (`paplay` / `speaker-test`) both before and after a host reboot.

### 5.6 Milestone 4 — Packages (`pacman` + Reviewed AUR)
- **Package Validation:** Strict allowlist regex (`^[a-z0-9@._+-]+$`, rejecting leading `-` or `.`) before passing names as discrete arguments.
- **Manifest Synchronization from Container State:** `packages::sync_manifest_from_container` queries `pacman -Qqen` (minus base seed `/etc/archboat-base-pkgs`) and `pacman -Qqem` inside the container, keeping `packages.toml` accurate even when the user installs or removes packages manually inside `archboat enter`.
- **Avoiding Partial Upgrades & Stale DBs (`pacman` `2A` + `3A`):**
  - Never run `pacman -Sy <pkg>` (partial upgrade) or install against an unrefreshed stale sync DB that fails 404.
  - `pkg search <query>`: parses `pacman -Ss` output inside container.
  - `pkg install <pkgs...>`: runs disk check, refreshes and upgrades safely (`sudo pacman -Syu --needed --noconfirm -- <pkgs>`, or reports pending system upgrades first when updates exist), syncs `packages.toml`, inspects `pacman -Ql -- <pkgs>` for `.desktop` files, and auto-exports those not in `unexported_apps`.
  - `pkg remove <pkgs...>`: runs `sudo pacman -Rns --noconfirm -- <pkgs>`, syncs `packages.toml`, and removes any `archboat-*.desktop` entries belonging exclusively to the removed package.
- **AUR (`2A` + `4A`, Virtual `provides`-Aware):**
  - Search via AUR RPC v5 (`https://aur.archlinux.org/rpc/v5/search/...`).
  - Before building (`pkg install --aur <pkg>`), clones `https://aur.archlinux.org/<pkg>.git` into `/home/dev/.cache/archboat/aur/<pkg>`, parses `.SRCINFO` `depends`/`makedepends`, and checks each dependency inside the container via `pacman -T` (installed check including virtual `provides` and version constraints) and `pacman -Sp` (official sync repo resolution including virtual `provides`, stripping version operators only for display/AUR lookup) so virtual provisions like `libpulse`, `java-runtime`, or `sh` resolve cleanly without false negatives; reports any missing AUR-only dependency for the user to review and install first (`4A`).
  - Extracts and displays full `PKGBUILD` + `.install` script to user (CLI prompt `[y/N]`, GUI modal). Never invokes `makepkg` without explicit approval.
  - Confirmed build runs `pacman -Syu --needed --noconfirm` (avoiding partial upgrade) followed by `makepkg -si --noconfirm` as `dev`, syncs `packages.toml`, and syncs `.desktop` entries shipped by `<pkg>`.

### 5.7 Milestone 5 — App Export & Safe Launching
- **Strict Desktop Parser (`archboat_core::desktop`, Change 5):**
  - Pure Rust FreeDesktop `[Desktop Entry]` parser.
  - **`app-id` restriction:** Derived from `<desktop-basename>` normalized to lowercase `[a-z0-9._-]`, no `/`, no `..`, no leading `.` or `-`, max 64 chars (`^[a-z0-9][a-z0-9._-]{0,63}$`), disambiguated safely if collisions occur.
  - **Control-character / newline rejection:** Rejects `\n`, `\r`, `\0`, and ASCII control characters in **every** exported `.desktop` field (`Name`, `GenericName`, `Comment`, `Exec`, `Icon`, `Categories`, `StartupWMClass`, `MimeType`, `app-id`)—failing export of malformed entries rather than writing injectable `.desktop` files.
  - Parses `Exec` into `ExecSpec { program, args }` per Desktop Entry spec quoting rules (never `sh -c`).
- **Safe Icon Copying (`Change 5`):**
  - Resolves icon name/path inside the container by verifying `realpath -e` (inside container) resolves strictly within allowed roots (`/usr/share/icons/`, `/usr/share/pixmaps/`, `/home/dev/.local/share/icons/`), is a regular file (not device/FIFO/symlink escaping allowed roots), has extension `.png`, `.svg`, or `.xpm`, and is <= 5 MiB.
  - Streams regular file bytes directly from the verified container path (never invoking `docker cp -L` across untrusted symlinks) and writes safely on host (`O_NOFOLLOW` / atomic temp-file rename) to `~/.local/share/archboat/icons/<app-id>.<ext>`.
- **Host Menu Entry & Cleanup:**
  - Writes `~/.local/share/applications/archboat-<app-id>.desktop` with `Exec=<archboat-bin> launch <app-id> %U`, `X-ArchBoat-Managed=true`, `X-ArchBoat-AppId=<app-id>`, validated via `desktop-file-validate` when present, and refreshes `update-desktop-database`.
  - `app unexport` / `pkg remove` / `destroy --purge-home` only deletes `.desktop` files that match `archboat-*.desktop` AND contain `X-ArchBoat-Managed=true`, plus their cached icons.
- **Headless Launch Logging & Desktop Notifications (`Change 6`):**
  - `archboat launch <app-id> [--prime] [args...]` runs from host desktop menus with no attached terminal.
  - On any failure (Docker stopped/unreachable, container missing, session socket unavailable, missing app-id, or immediate command startup failure within launch check):
    1. Logs timestamped details to `~/.local/share/archboat/logs/archboat.log`.
    2. Dispatches an urgent/normal desktop notification via `notify-send -a ArchBoat -i dialog-error ...` (mentioning app name, error summary, and `archboat logs`).

### 5.8 Milestone 6 — GUI (Tauri 2 + Svelte 5)
- **Zero-Polling Policy:** No tray daemon or background process when closed. Frontend stats polling (`docker stats --no-stream` + `statvfs`) runs only while the window is open/focused and stops immediately on close/hide.
- **Views:**
  1. **Setup Wizard:** Shown when container missing or `doctor` flags issues; shows diagnostic cards (with copyable `sudo` fix commands for `nvidia-container-toolkit`), memory/shared-folder config (enforcing canonical path checks & sensitive-folder warnings), and streaming build output.
  2. **Dashboard / Controls:** Container status badge, Start / Stop / Enter Terminal / Update / Rebuild / Destroy (typed confirmation modal for `--purge-home`), CPU %, RAM / Limit, and Home Volume / Host Disk gauges.
  3. **Apps Grid:** Searchable grid of container apps with icons, Launch button, Export to Host Menu toggle (persists `unexported_apps`), and per-app NVIDIA Prime toggle.
  4. **Packages:** Installed `pacman` + AUR lists, repo/AUR search, install/remove actions, and mandatory scrollable `PKGBUILD`/`.install` inspection modal before building AUR packages (including queued AUR restore/update).
  5. **Logs:** Reads `~/.local/share/archboat/logs/archboat.log` and container log tail.
  6. **Settings:** Memory limit, `shm_size`, `max_snapshots`, autostart (`systemd --user` toggle), shared folders manager, and a prominent **Security Notice** banner explaining ArchBoat is not a security sandbox and `docker` group access is root-equivalent.

### 5.9 Milestone 7 — Packaging & Documentation
- `packaging/PKGBUILD` builds `archboat` and `archboat-gui` from workspace source, installs binaries to `/usr/bin/`, installs ArchBoat's own `.desktop` and icon, and declares runtime deps (`docker`, `webkit2gtk-4.1`, `gtk3`, `xdg-utils`, `libnotify`) and optdep (`nvidia-container-toolkit`).
- `README.md` includes features, security notice (not a sandbox; `docker` group = root-equivalent), prerequisites, CLI/GUI usage, and complete uninstall instructions using **only targeted label-checked commands** (no `docker prune`) to remove package, `archboat-*.desktop`, `~/.config/archboat`, `~/.local/share/archboat`, user systemd unit, ArchBoat container/image/snapshots, and confirmation-gated `archboat-home` volume removal.

---

## 6. Verification & Testing Strategy

- **Unit Tests (`archboat-core`):**
  - `config.toml` and `packages.toml` parsing, defaults, serialization round-trips.
  - Shared folder path canonicalization & rejection of `/`, `$HOME`, `$HOME` parents (`/home`), `/run`, Docker socket, and sensitive warnings (`~/.ssh`, etc.).
  - Strict `.desktop` parser: `app-id` regex enforcement, newline/NUL/control-char rejection in every field, `Exec` quoting/field-code splitting, safe icon containment checks rejecting container symlinks escaping icon roots, and zero `sh -c` usage.
  - `doctor` parser & threshold tests, `docker` argv builders, snapshot retention selector (asserting `archboat.managed=true`, `archboat.role=snapshot`, AND `archboat.instance=<name>` are all matched and `docker prune` never appears in command builders).
- **Integration Tests (`archboat-core` / `archboat-cli`):**
  - Uses isolated test resources (`archboat-it-<pid>` container, `archboat-it-home-<pid>` volume, temp config/state dirs), **all labeled `archboat.managed=true`, `archboat.role=test` (or `test-base`/`test-snapshot`), `archboat.instance=archboat-it-<pid>`**.
  - Cleanup asserts `archboat.managed=true`, `archboat.role` (`test*`), AND `archboat.instance == <test-id>` via `docker inspect` before deleting test container/snapshots/volume, leaving `WinBoat` and real `archboat` resources untouched.
- **Milestone Acceptance Gates:** Stop after each milestone (1 through 7), check disk space against the 10 GB free floor before builds/pulls, ask before any `sudo` or host change, present exact test outputs and manual verification items, and report anything not directly tested.

---

## 7. Left to the Builder

- Exact crate versions in `Cargo.toml` and npm dependencies in `gui/package.json`.
- Visual styling and Svelte 5 component structure in `gui/src/`.
- Exact file/module split inside `crates/archboat-core/src/`.
