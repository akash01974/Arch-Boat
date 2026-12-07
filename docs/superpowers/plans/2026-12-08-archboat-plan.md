# ArchBoat Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans (or superpowers:subagent-driven-development if approved). Steps use checkbox (`- [ ]`) syntax for tracking. Stop after EVERY milestone, run its verification commands, present outputs, and wait for user approval before proceeding to the next milestone.

**Goal:** Build ArchBoat (`archboat-core`, `archboat` CLI, and `archboat-gui` Tauri 2 + Svelte 5 app) to manage a persistent Arch Linux Docker container with native Wayland/XWayland graphics, PipeWire audio, reviewed AUR packages, and desktop menu app export—without VMs, RDP, `--privileged`, or host-home mounts.

**Architecture:** A single Rust core library (`crates/archboat-core`) encapsulates config/manifest handling, read-only system diagnostics, safe `docker` CLI argument arrays (zero shell string concatenation), pre-start Wayland/X11/Pulse socket reconciliation with bounded labeled `docker commit` snapshots, `pacman`/reviewed-AUR management, strict `.desktop` parsing/export, and headless launch notifications. Both `crates/archboat-cli` (`archboat`) and `src-tauri` (`archboat-gui` + Svelte 5 `gui/`) call `archboat-core` directly.

**Tech Stack:** Rust (`1.99.1`), Cargo workspace (`clap`, `serde`, `toml`, `thiserror`, `sha2`, `chrono`, `ureq`/`reqwest`), Tauri 2 + Svelte 5 + Vite + TypeScript (`node v26.14.0`, `webkit2gtk-4.1`), Docker Engine (`29.10.1`), NVIDIA Container Toolkit (`nvidia-container-toolkit`), PipeWire (`1.6.12`), Hyprland (`wayland-1`, XWayland `DISPLAY=:1`).

**Spec:** [docs/superpowers/specs/2026-12-08-archboat-design.md](file:///home/akash/Projects/Arch-Boat/docs/superpowers/specs/2026-12-08-archboat-design.md)  
**Reference Script:** [archboat.sh](file:///home/akash/Projects/Arch-Boat/archboat.sh) (keep completely unchanged)

---

## Global Constraints

- **No host changes or code edits until plan approval.** Start implementation with **Milestone 1**, which is strictly read-only on host and Docker.
- **Ask before any `sudo` or host configuration change.** Provide exact rollback/undo commands alongside any request.
- **10 GB Free-Space Gate:** Before any `docker pull`, `docker build`, image rebuild, or large build step, run `df -B1 / /home` (or `statvfs`) and estimate added usage; if projected free space would drop below **10 GiB**, stop and ask the user.
- **No `docker prune` commands anywhere** (`system`, `container`, `image`, `volume`, `builder`, `network`). Leave `WinBoat` (`ghcr.io/dockur/windows:6.05`) and all non-ArchBoat containers/images/volumes untouched.
- **Universal Labels & Pre-Delete Guard:** Label every ArchBoat container, image, snapshot, volume, and test resource with `archboat.managed=true`, `archboat.role=...`, `archboat.instance=...`, and inspect labels before deleting anything (including test cleanup and volumes matching `config.home_volume`). If any existing unlabeled resource matches configured ArchBoat names, stop and ask the user.
- **Security Hard Floors:** Never `--privileged`, `--pid=host`, mounted Docker socket, host `$HOME` mount, `xhost +`, or `sh -c` concatenation of untrusted names/`.desktop` fields.
- **Keep `archboat.sh` unchanged.**

## Review Focus

1. **Docker creating a root-owned directory at missing Wayland socket path:** If `docker start` runs when `$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY` does not exist, Docker auto-creates an empty root-owned directory on the host. *Pinned in Milestone 2 Task 2.2 & Task 2.5 (`session::ensure_sockets_ready` & `autostart --wait-for-session` unit test).*
2. **Symlink bypass in `shared_folders` or container-to-host icon copy:** A symlink in user config pointing to `/home/akash` or `/run/docker.sock`, or a container icon symlink pointing to `/etc/shadow` or `../../`, could leak host/container files. *Pinned in Milestone 1 Task 1.2 (`config::validate_shared_folder` symlink test) & Milestone 5 Task 5.2 (`desktop::validate_container_icon_path` test).*
3. **Unset `XAUTHORITY` on Hyprland rootless XWayland (`DISPLAY=:1`):** Passing `-e XAUTHORITY=/tmp/xauth/auth` when the file wasn't created breaks X11 toolkits (as `archboat.sh` does when `XAUTHORITY` is unset). *Pinned in Milestone 2 Task 2.2 (`docker::build_exec_args` omits `XAUTHORITY` when absent) & Milestone 3 Task 3.3.*
4. **Desktop-entry newline injection or unsafe `app-id`:** Malicious `.desktop` `Name`/`Exec`/`Icon` values containing `\n`, `\r`, or `../` could inject extra desktop keys or escape `~/.local/share/archboat/icons/`. *Pinned in Milestone 5 Task 5.1 (`desktop::parse_desktop_entry` & `sanitize_app_id` tests).*
5. **Unbounded `docker commit` snapshot pile-up:** Repeated Wayland/config reconciliations creating unlabeled dangling snapshots could silently eat gigabytes of the 473 GB NVMe. *Pinned in Milestone 2 Task 2.2 & Task 2.5 (`lifecycle::select_snapshots_to_prune` matching `archboat.managed=true && archboat.role=snapshot && archboat.instance=<name>`, plus empirical symlink/layer-growth measurement).*

## Unverified Assumptions (Marked Clearly)

- **A1 (Disk sizes):** Exact compressed/uncompressed size of `archlinux:latest` + `base-devel`/Mesa packages (~1.2–1.8 GB) and Rust+Tauri `target/` (~2.5–4.0 GB) are estimates until Milestone 2/6 run.
- **A2 (Default GLX/Vulkan GPU inside container):** Once `nvidia-container-toolkit` injects NVIDIA ICDs/GLVND files alongside Mesa Intel (`card1`/`renderD128` vs `card0`/`renderD129`), whether `glxinfo -B` defaults to Intel automatically or needs `__GLX_VENDOR_LIBRARY_NAME=mesa` pinned by default is unverified until Milestone 3.
- **A3 (Hyprland `XAUTHORITY` unset across X11 clients):** Whether all X11 test apps (`glxgears`/`xeyes`) connect cleanly over `/tmp/.X11-unix/X1` from inside Docker without `XAUTHORITY` or `xhost +` (uid 1000 matching host uid 1000) is unverified until Milestone 3.
- **A4 (Tauri 2 CLI / local crates):** `cargo-tauri` is not installed globally; assuming `npm install -D @tauri-apps/cli` in `gui/` plus `tauri`/`tauri-build` crates compile cleanly against host `webkit2gtk-4.1` (`2.54.4`) and `gtk+-3.0` (`3.24.52`). Exact additional Arch deps (e.g. `libayatana-appindicator` if tray omitted, `patchelf` if bundling AppImage — disabled since Arch `PKGBUILD` targets native binary) unverified until Milestone 6/7.
- **A5 (`pacman` / AUR mirror reachability inside container):** Assuming host DNS and Arch mirrors work from Docker bridge network without extra daemon DNS config, unverified until Milestone 2/4.
- **A6 (Tauri build system headers):** Confirmed `webkit2gtk-4.1` and `gtk+-3.0` headers/pkg-config are present; whether Tauri 2 crate builds cleanly with existing host `openssl`/`libayatana-appindicator`/`xdg-utils` without extra `-dev`/header packages is unverified until Milestone 6.

---

## Milestone 1: Environment Check (`archboat doctor`) — Read-Only

**Estimated additional disk usage:** ~150–300 MB (`target/` debug build for `archboat-core` + `archboat-cli` + Cargo dependencies; zero Docker images/containers created). Cumulative free space stays ~48 GB (> 10 GB gate).  
**Sudo / host config changes:** None (strictly read-only).

### Files to Create or Change
- Create: `Cargo.toml` (workspace root: `crates/archboat-core`, `crates/archboat-cli`; `src-tauri` added in Milestone 6)
- Create: `crates/archboat-core/Cargo.toml`
- Create: `crates/archboat-core/src/lib.rs`
- Create: `crates/archboat-core/src/error.rs`
- Create: `crates/archboat-core/src/config.rs` (XDG config/state paths, `Config`, `SharedFolder` symlink/security validator, `PackagesManifest`)
- Create: `crates/archboat-core/src/session.rs` (host session, Wayland/X11/Xauth/Pulse socket & `loginctl` detection)
- Create: `crates/archboat-core/src/doctor.rs` (read-only probes + parsers for Docker, GPU/NVIDIA toolkit, display, audio, disk space)
- Create: `crates/archboat-cli/Cargo.toml`
- Create: `crates/archboat-cli/src/main.rs` (`archboat doctor [--json]`)

### Tasks (Ordered)
- [ ] **Task 1.1: Workspace scaffold & `Config` / `PackagesManifest` (`crates/archboat-core/src/config.rs`)**
  - *Produces:* `Config`, `SharedFolder`, `PackagesManifest`, `Paths`, `Config::load_or_default`, `Config::save`, `validate_shared_folder(host_path: &Path, container_path: &Path, home_dir: &Path, docker_sock: Option<&Path>) -> Result<ValidatedFolder, ArchBoatError>`.
  - Unit tests (write failing tests first):
    - `test_config_defaults_match_spec` (`memory_limit == "10g"`, `shm_size == "2g"`, `cpus == None`, `autostart == false`, `max_snapshots == 1`, `shared_folders.is_empty()`).
    - `test_config_roundtrip_toml` (serialize -> parse preserves custom settings, `prime_apps`, `unexported_apps`).
    - `test_shared_folder_rejects_root_home_parents_run_and_docker_sock` (tests `/`, `$HOME`, `/home`, `/run`, `/var/run`, `/run/docker.sock`, plus symlink pointing to `$HOME` or `/run/docker.sock` via `tempfile::tempdir()`).
    - `test_shared_folder_warns_sensitive_dirs` (canonicalized `~/.ssh`, `~/.gnupg` return `ValidatedFolder { sensitive_warning: Some(...), .. }` rather than silently passing).
  - Run: `cargo test -p archboat-core config` -> pass.
- [ ] **Task 1.2: Read-only host session & GPU node detector (`crates/archboat-core/src/session.rs`)**
  - *Produces:* `HostSession`, `DriDevice { card_or_render: PathBuf, gid: u32, pci_slot: Option<String>, vendor: GpuVendor }`, `detect_host_session() -> HostSession`, `parse_dri_devices_from_sysfs(...)`.
  - Unit tests:
    - `test_detect_session_wayland_xwayland_without_xauth` (mock env `XDG_SESSION_TYPE=wayland`, `WAYLAND_DISPLAY=wayland-1`, `DISPLAY=:1`, `XAUTHORITY` unset -> `has_wayland=true`, `has_x11=true`, `xauthority=None`).
    - `test_detect_session_x11_only` (`WAYLAND_DISPLAY` unset, `DISPLAY=:0`, `XAUTHORITY=/tmp/xauth`).
    - `test_dri_pci_vendor_distinguishes_intel_card1_nvidia_card0` (verifies PCI vendor `0x8086` -> Intel `card1`/`renderD128`, `0x10de` -> NVIDIA `card0`/`renderD129` without hardcoding `card0`).
  - Run: `cargo test -p archboat-core session` -> pass.
- [ ] **Task 1.3: Read-only `doctor` engine (`crates/archboat-core/src/doctor.rs`)**
  - *Consumes:* `session::detect_host_session`, `config::Paths`, `config::Config`.
  - *Produces:* `CheckStatus::{Pass, Warn, Fail}`, `CheckResult`, `DoctorReport`, `run_checks(paths: &Paths) -> DoctorReport`, plus pure parsers `evaluate_gpu_status(...)`, `evaluate_disk_status(avail_bytes, total_bytes, mount)`, `evaluate_systemd_graphical_session(...)`, `check_unlabeled_archboat_resources(...)`.
  - Unit tests:
    - `test_doctor_gpu_missing_toolkit_emits_warn_with_1a_fix` (NVIDIA PCI present, `nvidia-ctk` absent / runtime missing -> `Warn`, fix includes `sudo pacman -S nvidia-container-toolkit` and notes Milestone 3 requirement).
    - `test_doctor_disk_thresholds` (< 5 GiB -> `Fail`, 5–15 GiB -> `Warn`, >= 15 GiB -> `Pass`).
    - `test_doctor_docker_no_socket_access_suggests_usermod` (`docker info` permission denied -> `Fail` with `usermod -aG docker` fix and root-equivalent security warning).
    - `test_doctor_graphical_session_target_check` (`active` -> `Pass`; `inactive` -> `Warn` noting autostart dependency).
    - `test_doctor_detects_unlabeled_matching_resources` (existing container/volume named `archboat`/`archboat-home` without `archboat.managed=true` -> `Warn` asking user what to do rather than claiming managed).
    - `test_doctor_no_writes_verified` (verify `doctor::run_checks` never creates `~/.config/archboat` or `~/.local/share/archboat` when given a fresh `TempDir`).
  - Run: `cargo test -p archboat-core doctor` -> pass.
- [ ] **Task 1.4: CLI `archboat doctor` (`crates/archboat-cli/src/main.rs`)**
  - *Consumes:* `archboat_core::doctor::run_checks`.
  - Implements `archboat doctor [--json]` printing status table, exact suggested fixes, and exit code (`0` on Pass/Warn, `1` on Fail).
  - Run `cargo run -p archboat-cli -- doctor` and `cargo run -p archboat-cli -- doctor --json`.

### Tests & Exact Commands
```bash
cargo test -p archboat-core
cargo run -p archboat-cli -- doctor
cargo run -p archboat-cli -- doctor --json
```

### Pass Criteria & Manual Checks
- **Pass criteria:** All unit tests in `archboat-core` pass; `archboat doctor` runs cleanly without creating config/state dirs or Docker resources, reports Docker `29.10.1` (`Pass`, noting `docker` group root-equivalence), GPU toolkit (`Warn` on missing `nvidia-container-toolkit` with Intel `card1`/`renderD128` vs NVIDIA `card0`/`renderD129` mapped accurately and exact `pacman` + `nvidia-ctk` fix), Display (`wayland-1`, `DISPLAY=:1`, Hyprland, `XAUTHORITY` unset noted OK), Audio (`PipeWire` via `/run/user/1000/pulse/native`), and Disk (`~49G` / exact GiB free).
- **Manual check for user:** Review `archboat doctor` output against your machine specs and confirm Milestone 1 before proceeding to Milestone 2.

---

## Milestone 2: Container Lifecycle & Autostart

**Estimated additional disk usage:** ~1.4–2.1 GB (`archlinux:latest` pull + `archboat:latest` image build ~1.2–1.6 GB + isolated integration test container/volume transient ~0.2–0.4 GB, cleaned up immediately). **Free-space gate:** verify `free >= 10 GiB` after estimate before running `docker build` (currently ~48 GB -> ~46 GB projected).  
**Sudo / host config changes:** None required in Milestone 2 (runs in Decision `1A` Intel-only fallback if `nvidia-container-toolkit` is not yet installed; autostart service remains disabled by default, unit file test uses isolated temp dir or only toggles if requested).

### Files to Create or Change
- Create: `crates/archboat-core/src/docker.rs` (`Dockerfile` template matching `archboat.sh`, strict `Command::new("docker")` arg builders, label inspector, `docker commit` / targeted `docker rmi` / `docker rm` / `docker volume rm` with label checks)
- Create: `crates/archboat-core/src/lifecycle.rs` (`create`, `start`, `stop`, `enter`, `status`, `update`, `destroy`, session reconciliation, bounded snapshot pruning, `--wait-for-session`)
- Create: `crates/archboat-core/src/autostart.rs` (`~/.config/systemd/user/archboat-container.service` generator & `systemctl --user` toggle)
- Create: `crates/archboat-core/src/logs.rs` (rotating logger to `~/.local/share/archboat/logs/archboat.log`, max 1 MiB)
- Create: `crates/archboat-core/tests/lifecycle_integration.rs` (isolated `archboat-it-<pid>` container + `archboat-it-home-<pid>` volume tests)
- Modify: `crates/archboat-core/src/lib.rs`, `crates/archboat-cli/src/main.rs` (add `create`, `start`, `stop`, `enter`, `exec`, `status`, `update`, `destroy`, `autostart`, `logs` subcommands)

### Tasks (Ordered)
- [ ] **Task 2.1: Safe Docker command & label builders (`crates/archboat-core/src/docker.rs`)**
  - *Produces:* `DockerClient`, `ContainerLabels`, `build_run_args(...)`, `build_exec_args(...)`, `assert_managed_label(...)`, `detect_unlabeled_collision(...)`, `check_free_disk_for_operation(...)`.
  - Unit tests:
    - `test_run_args_match_security_and_performance_rules` (no `--privileged`, no `--pid=host`, no `docker.sock`, `--restart no`, `--init`, `--memory 10g`, `--shm-size 2g`, no `--cpus` when `None`, Intel-only omits `--gpus all`, NVIDIA mode adds `--gpus all -e NVIDIA_DRIVER_CAPABILITIES=all`, directory mounts for `/tmp/.X11-unix`, `$RT/pulse`, `$STATE/x`, all `archboat.*` labels present).
    - `test_exec_args_omit_xauthority_when_unset` (when `xauth_copied=false`, `-e XAUTHORITY` is absent).
    - `test_assert_managed_label_blocks_unlabeled_winboat_and_unlabeled_volume` (mock inspect JSON for `WinBoat` and an unlabeled `archboat-home` volume lacking `archboat.managed=true` -> both return `Err(UnmanagedResource)`).
    - `test_no_docker_prune_commands_generated` (static assertion/test helper scanning all constructed subcommands).
  - Run: `cargo test -p archboat-core docker` -> pass.
- [ ] **Task 2.2: Session socket guard, zero-loss rename reconciliation & instance-filtered snapshot retention (`crates/archboat-core/src/lifecycle.rs`)**
  - *Consumes:* `docker::*`, `session::*`, `config::*`.
  - *Produces:* `ensure_sockets_ready`, `needs_reconciliation`, `select_snapshots_to_prune(snapshots: &[SnapshotInfo], instance: &str, role: &str, max_snapshots: usize) -> Vec<String>`, `reconcile_and_start(...)`.
  - Unit tests:
    - `test_ensure_sockets_ready_fails_if_wayland_socket_missing` (prevents `docker start` creating a root-owned dir when socket doesn't exist).
    - `test_reconcile_detects_wayland_or_gpu_mode_or_config_drift` (`wayland-0` vs `wayland-1`, `intel-only` vs `nvidia`, `shared_folders` change -> `true`).
    - `test_snapshot_pruning_filters_by_instance_and_role_and_caps_layers` (snapshots for `archboat-it-999` or `role=base` are never selected when pruning `instance="archboat", role="snapshot"`; enforces `max_snapshots=1` and warns/triggers flatten above `max_commit_layers=8`).
    - `test_reconciliation_keeps_old_container_until_new_starts` (mock sequence test verifying rename `<name>-prev-<ts>`, start replacement, rollback on replacement start failure, delete `<name>-prev-<ts>` only after healthy start).
  - Run: `cargo test -p archboat-core lifecycle` -> pass.
- [ ] **Task 2.3: Autostart user service generator (`[Install]` + `graphical-session.target`) & socket waiter (`crates/archboat-core/src/autostart.rs`)**
  - *Produces:* `render_systemd_unit(archboat_bin: &Path) -> String`, `wait_for_session_sockets(rt_dir: &Path, timeout: Duration) -> Result<SessionSockets>`, `set_autostart(...)`.
  - Unit tests:
    - `test_systemd_unit_waits_for_graphical_session_and_includes_install_section` (asserts `After=graphical-session.target pipewire-pulse.service`, `PartOf=graphical-session.target`, `ExecStart=... start --wait-for-session`, `[Install]` with `WantedBy=graphical-session.target`).
    - `test_wait_for_session_sockets_succeeds_once_wayland_and_pulse_appear` (tempdir test creating sockets on background thread after 100ms).
    - `test_wait_for_session_sockets_times_out_cleanly` (200ms timeout -> returns `Err(SessionTimeout)`).
  - Run: `cargo test -p archboat-core autostart` -> pass.
- [ ] **Task 2.4: Full lifecycle commands & CLI wiring (`create`, `start`, `stop`, `enter`, `exec`, `status`, `update`, `destroy`)**
  - *Consumes:* `docker`, `lifecycle`, `autostart`, `logs`.
  - Adds `archboat exec [--prime] [-- <cmd> [args...]]` sharing the exact same non-shell env & `/usr/local/bin/prime` wrapper path as headless `launch`.
  - `create` and `destroy` refuse to delete or overwrite unlabeled containers/volumes matching config (prompting user instead); `--purge-home` strictly requires `archboat.managed == "true"` on the volume plus interactive `"archboat-home"` confirmation.
  - Run disk-space gate check (`df -B1 /`) before running live Docker integration tests!
- [ ] **Task 2.5: Isolated Lifecycle Integration Tests & Symlink / Layer-Growth Measurement (`crates/archboat-core/tests/lifecycle_integration.rs`)**
  - Uses isolated `archboat-it-<pid>` container, `archboat-it-home-<pid>` volume (labeled `archboat.managed=true`, `archboat.role=test` / `test-base` / `test-snapshot`, `archboat.instance=archboat-it-<pid>`), and `tempfile::TempDir`.
  - Tests:
    1. Empirically test whether a stable host symlink as Wayland mount source avoids container recreation when target switches between two test socket files across `stop`/`start`; document finding (`recreation avoided` vs `recreation required`) and switch container mount strategy if symlink succeeds cleanly!
    2. If recreation is used, run 3 consecutive `docker commit` + recreate cycles on the isolated test container, measure `RootFS.Layers` count and disk growth, verify bounded cleanup leaves <= `max_snapshots` test snapshots for `archboat.instance=archboat-it-<pid>` without touching real `archboat` or `WinBoat`, and verify `--rebuild-image` flattens layers cleanly.
    3. Verify `create` -> `/home/dev/persist_check.txt` -> `stop` -> `start` -> `exec -- cat /home/dev/persist_check.txt` -> `destroy` (volume kept) -> `create` -> file survived -> `update` -> teardown asserting `archboat.managed=true && archboat.role=test* && archboat.instance=archboat-it-<pid>` on container, test snapshots, and volume.

### Tests & Exact Commands
```bash
cargo test -p archboat-core
# Disk check before pulling archlinux:latest / building image:
df -h / /home
# Run isolated integration suite (with test-only container & volume):
cargo test -p archboat-core --test lifecycle_integration -- --ignored --nocapture
# Verify host containers/volumes untouched (WinBoat still intact, no test leftovers):
docker ps -a && docker volume ls
```

### Pass Criteria & Manual Checks
- **Pass criteria:** All unit tests + `lifecycle_integration` pass (`persist_check.txt` survives `destroy` + `create`; test container and test volume cleaned up via label-verified teardown; `WinBoat` untouched; `--restart no` verified in `docker inspect`).
- **Manual check for user:** Optionally run `cargo run -p archboat-cli -- create`, `enter` (interactive shell), `status`, `stop`, `destroy`, `create` to observe persistent `/home/dev` interactively, and confirm Milestone 2.

---

## Milestone 3: Graphics & Audio (Intel Default, `prime` NVIDIA, PipeWire, Reboot Survival)

**Estimated additional disk usage:** ~20–40 MB host (`nvidia-container-toolkit` ~20 MB + minimal X11 test tool like `xorg-xeyes` or `mesa-demos` inside container if needed; `glxinfo`/`glxgears` are already in `mesa-utils`). Free space remains ~46 GB.  
**Sudo / host config changes (REQUIRES USER APPROVAL BEFORE RUNNING):**
1. Check/back up any existing `/etc/docker/daemon.json` first: `if [ -f /etc/docker/daemon.json ]; then sudo cp -a /etc/docker/daemon.json /etc/docker/daemon.json.pre-archboat.bak; fi` (noting we already verified `/etc/docker/daemon.json` does not exist prior to ArchBoat)
2. Install `nvidia-container-toolkit`: `sudo pacman -S --needed nvidia-container-toolkit`
3. Configure Docker runtime (`/etc/docker/daemon.json`): `sudo nvidia-ctk runtime configure --runtime=docker`
4. Restart Docker daemon: `sudo systemctl restart docker`
- **Undo instructions (surgical revert):**
  1. If `/etc/docker/daemon.json.pre-archboat.bak` exists, restore it: `sudo mv /etc/docker/daemon.json.pre-archboat.bak /etc/docker/daemon.json`. Otherwise, verify `/etc/docker/daemon.json` contains only ArchBoat's `runtimes.nvidia` change and remove only what ArchBoat added (removing the file only if ArchBoat created it fresh and no non-ArchBoat keys exist).
  2. `sudo systemctl restart docker`
  3. `sudo pacman -Rns nvidia-container-toolkit`

### Files to Create or Change
- Modify: `crates/archboat-core/src/docker.rs` (set default Intel GPU `ENV` vars directly in `Dockerfile` and shared non-shell `exec`/`launch` env, not only `/etc/profile.d`; ensure `/usr/local/bin/prime` overrides cleanly; add container-side Wayland/X11/audio verification helpers if needed)
- Modify: `crates/archboat-core/src/lifecycle.rs` (verify reconciliation triggers cleanly when upgrading from `intel-only` to `nvidia` mode after toolkit installation)
- Create: `crates/archboat-core/tests/graphics_audio_integration.rs` (automated `--ignored` checks for `glxinfo -B`, `prime glxinfo -B`, `vulkaninfo --summary`, `pactl info` / `paplay` tone/silence test, X11 connection without `XAUTHORITY` / without `xhost +`, and Wayland socket check via the exact non-shell `exec` path)

### Tasks (Ordered)
- [ ] **Task 3.1: Request approval & configure `nvidia-container-toolkit` (Host `sudo` gate)**
  - Present exact `sudo` commands (including `daemon.json` pre-flight backup check) and surgical undo steps above; wait for explicit user yes before running.
  - After configuration, re-run `archboat doctor` and verify GPU check turns from `Warn` to `Pass` (`nvidia` runtime active).
- [ ] **Task 3.2: Pin Intel-default in container `ENV` + shared `exec` path & verify `prime` NVIDIA offload**
  - Create/reconcile `archboat` container in `nvidia` mode (`--gpus all`).
  - Run `glxinfo -B` and `prime glxinfo -B` via `archboat exec` (the exact same non-shell `docker exec` code path used by desktop menu `archboat launch`, NOT `bash -l`).
  - If default `glxinfo -B` or `vulkaninfo` picks NVIDIA instead of Intel due to mounted NVIDIA GLVND/ICD files, pin Intel Mesa default env (`__GLX_VENDOR_LIBRARY_NAME=mesa`, Intel Vulkan ICD) directly in `Dockerfile` `ENV` and shared `exec`/`launch` env (NOT only `/etc/profile.d`), update `/usr/local/bin/prime` to override cleanly for NVIDIA, rebuild/reconcile, and re-verify via `archboat exec`.
- [ ] **Task 3.3: Verify X11 with `XAUTHORITY` unset (no `xhost +`), Wayland, and PipeWire audio**
  - Verify `XAUTHORITY` is unset on Hyprland host (`DISPLAY=:1`), confirm `xhost +` is NOT invoked, and run `glxgears` (short timed window or `timeout 2s glxgears` / X11 query) + a Wayland-native client (e.g., `weston-info` / `wayland-info` or GTK/Qt Wayland probe) inside the container.
  - Verify `pactl info` inside container reports host `PulseAudio (on PipeWire 1.6.12)` and test audio playback (`paplay` / `speaker-test -t sine -f 440 -l 1`).
- [ ] **Task 3.4: Reboot survival verification**
  - Add automated integration test `graphics_audio_integration.rs` (and test pre-reboot), verify `archboat` stays stopped at boot when `autostart = false`, then ask user to perform a host reboot (or verify socket reconciliation + `glxinfo -B`, `prime glxinfo -B`, and audio right after reboot).

### Tests & Exact Commands
```bash
cargo run -p archboat-cli -- doctor
cargo test -p archboat-core --test graphics_audio_integration -- --ignored --nocapture
# Explicit CLI checks:
cargo run -p archboat-cli -- exec -- glxinfo -B
cargo run -p archboat-cli -- exec -- prime glxinfo -B
cargo run -p archboat-cli -- exec -- pactl info
```

### Pass Criteria & Manual Checks
- **Pass criteria:** `glxinfo -B` reports Intel UHD Graphics (`Mesa Intel`), `prime glxinfo -B` reports `NVIDIA GeForce RTX 3050 Laptop GPU`, `DISPLAY=:1` X11 window opens with `XAUTHORITY` unset and without `xhost +`, Wayland client connects via `/tmp/runtime/wayland-0`, and `pactl info` + `speaker-test`/`paplay` produce audio via PipeWire.
- **Manual check for user:** Confirm audio actually plays through speakers/headphones during the sound test, visually confirm the X11/Wayland test windows appear on Hyprland, and **reboot the host**, then re-run `archboat start` + `glxinfo -B` / `prime glxinfo -B` / sound check to confirm post-reboot survival before approving Milestone 3.

---

## Milestone 4: Packages (`pacman` + Reviewed AUR + `packages.toml`)

**Estimated additional disk usage:** ~100–400 MB (depending on test repo/AUR packages installed during verification, e.g., a lightweight GUI app like `xournalpp` or `feh` + small AUR test package). **Free-space gate:** checked before install/restore.  
**Sudo / host config changes:** None.

### Files to Create or Change
- Create: `crates/archboat-core/src/packages.rs` (package-name validator `^[a-z0-9@._+-]+$`, `pacman -Ss`/`-Syu`/`-Rns`/`-Ql`/`-Qqen`/`-Qqem`/`-T`/`-Sp` parsers, AUR RPC v5 client, `.SRCINFO` dependency check handling virtual `provides` for `4A`, `PKGBUILD`/`.install` fetcher, `makepkg -si` runner, `packages.toml` live manifest sync & restore)
- Create: `crates/archboat-core/tests/packages_integration.rs` (isolated test container testing `pacman` search/install/remove, manual `pacman` install sync via `pacman -Qqen`/`-Qqem`, virtual `provides` dep check, and `packages.toml` persistence across `destroy` + `create`)
- Modify: `crates/archboat-core/src/lib.rs`, `crates/archboat-core/src/lifecycle.rs` (call `packages::sync_manifest_from_container` before snapshot/rebuild and `packages::restore_pacman` on `create` / `update --rebuild-image`, returning pending `aur` review items per `2A`), `crates/archboat-cli/src/main.rs` (`pkg search|install|remove|aur-inspect|sync|restore` subcommands)

### Tasks (Ordered)
- [ ] **Task 4.1: Package validator, `pacman` sync/upgrade guards, virtual-`provides` AUR dep checker & `packages.toml` sync (`crates/archboat-core/src/packages.rs`)**
  - *Produces:* `validate_pkg_name`, `parse_pacman_search`, `sync_manifest_from_container(container, base_seed_pkgs)`, `check_aur_deps_with_provides(container, deps)` (using `pacman -T` for installed virtual/versioned deps + `pacman -Sp` for official repo virtual `provides`), `build_pacman_install_args(...)` (always `pacman -Syu --needed --noconfirm -- <pkgs>`, NEVER `pacman -Sy <pkg>` partial upgrade or unrefreshed `-S`), `PackagesManifest`.
  - Unit tests:
    - `test_validate_pkg_name_rejects_shell_and_flags` (rejects `foo;rm`, `-rf`, `../bar`, spaces, uppercase invalid flags; accepts `lib32-mesa`, `ttf-fira-code`, `zen-browser-bin`, `g++` -> `gcc`).
    - `test_parse_pacman_search_extracts_repo_name_ver_installed` (parses realistic `pacman -Ss` output).
    - `test_sync_manifest_from_container_excludes_base_seed_keeps_manual_native_and_foreign` (verifies `pacman -Qqen` minus `/etc/archboat-base-pkgs` + `pacman -Qqem` preserves manually installed packages from `enter`).
    - `test_pacman_install_never_emits_partial_upgrade_sy` (asserts `-Syu --needed` and rejects `-Sy` without `-u`).
    - `test_aur_dep_checker_handles_virtual_provides_and_version_bounds` (e.g., `libpulse`, `java-runtime>=17`, `sh` satisfied by `pacman -T` / `pacman -Sp` while missing AUR-only dep is flagged clearly).
  - Run: `cargo test -p archboat-core packages` -> pass.
- [ ] **Task 4.2: AUR clone + `PKGBUILD` / `.install` review gate (`2A` & `4A`)**
  - *Produces:* `AurPreview { pkgname, pkgbuild: String, install_script: Option<String>, missing_aur_deps: Vec<String> }`, `fetch_aur_preview(container, pkgname) -> Result<AurPreview>`, `build_reviewed_aur(container, pkgname) -> Result<()>`.
  - Unit test verifying `makepkg` command builder refuses execution unless explicit `ReviewedApproval` token is passed (type-level / flow guard) and runs `pacman -Syu --needed` rather than partial upgrade.
- [ ] **Task 4.3: Restore & live sync flow (`create`, `update --rebuild-image`, `pkg sync`, `pkg restore`) & CLI `pkg` subcommands**
  - CLI `archboat pkg install --aur <pkg>` prints full `PKGBUILD` (and `.install`) and prompts `Proceed with makepkg? [y/N]` before building.
  - `create` and `update --rebuild-image` sync `packages.toml` from `pacman -Qqen`/`-Qqem` prior to rebuild, restore `pacman` list automatically (`2A`), and list/prompt `aur` list interactively (`pkg restore`).
- [ ] **Task 4.4: Package integration test (`packages_integration.rs`)**
  - On isolated test container (`archboat-it-pkg-<pid>` + `archboat-it-pkg-home-<pid>`): `pkg search`, `pkg install` a small repo package, simulate manual `pacman -S` inside container + verify `pkg sync` captures it into `packages.toml`, `destroy` + `create` and verify `packages.toml` auto-restored both packages, test virtual-`provides` AUR dep resolution + `PKGBUILD` preview (abort on decline / build tiny pure AUR pkg on confirm), `pkg remove` updates `packages.toml`, label-checked teardown.

### Tests & Exact Commands
```bash
cargo test -p archboat-core packages
cargo test -p archboat-core --test packages_integration -- --ignored --nocapture
cargo run -p archboat-cli -- pkg search firefox
cargo run -p archboat-cli -- pkg install --aur <test-aur-pkg> # verifies PKGBUILD shown before prompt
```

### Pass Criteria & Manual Checks
- **Pass criteria:** Unit tests pass; `pacman` search/install/remove update `packages.toml`; recreated container restores `pacman` list automatically; AUR install displays `PKGBUILD` before any `makepkg` invocation and aborts cleanly if declined.
- **Manual check for user:** Run `archboat pkg install` on a package of your choice and `archboat pkg install --aur <pkg>`, verify the `PKGBUILD` review screen displays cleanly before building, and confirm Milestone 4.

---

## Milestone 5: App Export (`.desktop`, Icons, Headless `launch`, Notifications)

**Estimated additional disk usage:** ~50–150 MB (icons/test GUI package if not already installed in Milestone 4). Free space remains ~45 GB.  
**Sudo / host config changes:** None (writes only inside `~/.local/share/applications/archboat-*.desktop`, `~/.local/share/archboat/icons/`, and `~/.local/share/archboat/logs/`).

### Files to Create or Change
- Create: `crates/archboat-core/src/desktop.rs` (FreeDesktop `[Desktop Entry]` parser, strict `app-id` validator, newline/NUL/control-char validator for all fields, `Exec` tokenizer/arg builder, safe icon path containment & non-symlink host writer, host `.desktop` renderer & label-checked unexporter)
- Create: `crates/archboat-core/src/notify.rs` (`notify-send` launcher + `archboat.log` failure writer for terminal-free `archboat launch`)
- Create: `crates/archboat-core/tests/desktop_integration.rs` (exports real container `.desktop` app, validates with `desktop-file-validate`, tests `archboat launch` from stopped container, verifies unexport/remove deletes only `X-ArchBoat-Managed=true` files)
- Modify: `crates/archboat-core/src/lib.rs`, `crates/archboat-core/src/packages.rs` (trigger package-owned auto-export per `3A` and cleanup on `pkg remove`), `crates/archboat-cli/src/main.rs` (`app list|export|unexport|sync`, `launch <app-id> [--prime] [args...]`)

### Tasks (Ordered)
- [ ] **Task 5.1: Pure-Rust `.desktop` parser, `app-id` & newline guards (`crates/archboat-core/src/desktop.rs`)**
  - *Produces:* `DesktopEntry`, `ExecSpec`, `sanitize_app_id(raw: &str) -> Result<String>`, `validate_desktop_field(key: &str, val: &str) -> Result<&str>`, `parse_desktop_entry(content: &str) -> Result<DesktopEntry>`, `parse_exec_tokens(exec: &str) -> Result<ExecSpec>`, `render_host_desktop_entry(...)`.
  - Unit tests (write failing tests first):
    - `test_sanitize_app_id_restricts_to_safe_filename_chars` (accepts `firefox`, `org.kde.kate`, rejects `../evil`, `a/b`, `.hidden`, `-flag`, empty, >64 chars, spaces/semicolons).
    - `test_rejects_newlines_and_nul_in_every_exported_field` (injects `\nExec=sh -c ...` or `\r` or `\0` into `Name`, `GenericName`, `Comment`, `Icon`, `Categories`, `StartupWMClass`, `MimeType`, `Exec` -> all rejected with `Err`).
    - `test_exec_parsing_handles_quotes_and_field_codes_without_sh` (parses `"/usr/bin/my app" --flag=%U "arg two"` into discrete argv array `[ "/usr/bin/my app", "--flag", ... ]`, strips `%i`/`%c`/`%k`).
    - `test_render_host_desktop_sets_managed_marker_and_archboat_launch` (outputs `X-ArchBoat-Managed=true`, `X-ArchBoat-AppId=...`, `Exec=<bin> launch <app-id> %U`).
  - Run: `cargo test -p archboat-core desktop` -> pass.
- [ ] **Task 5.2: Safe container icon resolution & copying + managed-only cleanup**
  - *Produces:* `validate_container_icon_candidate(resolved_path: &str) -> Result<IconExt>`, `copy_icon_safely(...)` (checks `realpath -e` inside container lies under `/usr/share/icons/`, `/usr/share/pixmaps/`, or `/home/dev/.local/share/icons/`, checks regular file & size <= 5 MiB, streams bytes instead of `docker cp -L`, writes with `O_NOFOLLOW`/atomic rename), `remove_managed_host_desktop(...)` (only deletes files matching `archboat-*.desktop` with `X-ArchBoat-Managed=true`).
  - Unit tests:
    - `test_icon_path_rejects_symlinks_escaping_icon_roots` (`/etc/passwd`, `/tmp/runtime/wayland-0`, `/usr/share/icons/../../etc/shadow`, non-regular files -> rejected).
    - `test_unexport_never_deletes_unmanaged_desktop_file` (hand-created `archboat-custom.desktop` lacking `X-ArchBoat-Managed=true` is left untouched).
  - Run: `cargo test -p archboat-core desktop` -> pass.
- [ ] **Task 5.3: Headless `archboat launch` + desktop notification on failure (`crates/archboat-core/src/notify.rs`)**
  - *Consumes:* `lifecycle::start`, `desktop::*`, `logs::*`.
  - On launch error (stopped Docker, missing container, missing socket, bad `app-id`, spawn failure): writes timestamped error to `archboat.log` and invokes `notify-send -a ArchBoat -u critical ...`.
  - Unit tests: `test_launch_failure_logs_and_invokes_notifier` (mock notifier command/capture + verify log file line written).
- [ ] **Task 5.4: Package-owned auto-export (`3A`), `app` CLI & integration test (`desktop_integration.rs`)**
  - Uses an isolated test container (`archboat-it-desk-<pid>`, labeled `archboat.managed=true`, `archboat.role=test`), isolated test home volume (`archboat-it-desk-home-<pid>`), and temporary `XDG_DATA_HOME`/`XDG_CONFIG_HOME` so host `~/.local/share/applications` and real `archboat` stay untouched during automated tests.
  - Installs a small GUI app inside the test container, verifies exported `archboat-<id>.desktop` passes `desktop-file-validate`, tests stopping the test container and calling `launch <id>` (verifying container starts and launches the app), verifies `pkg remove` removes only the `X-ArchBoat-Managed=true` desktop entry + icon, and asserts labels before test teardown.

### Tests & Exact Commands
```bash
cargo test -p archboat-core -- desktop notify
cargo test -p archboat-core --test desktop_integration -- --ignored --nocapture
desktop-file-validate ~/.local/share/applications/archboat-*.desktop
```

### Pass Criteria & Manual Checks
- **Pass criteria:** All unit and integration tests pass; `desktop-file-validate` passes cleanly on exported entries; launching via `archboat launch` from a stopped container starts the container and opens the app; forcing a failure (e.g. launching a nonexistent app-id or with container stopped/missing in test) writes `archboat.log` and sends a desktop notification; uninstalling removes `archboat-<id>.desktop` and leaves non-ArchBoat `.desktop` files intact.
- **Manual check for user:** Stop the container (`archboat stop`), open your Hyprland app launcher (rofi/wofi/walker), launch the exported `(ArchBoat)` app from the menu (verifying it auto-starts the container and opens on desktop), then uninstall the app (`archboat pkg remove`) and confirm its launcher entry disappears.

---

## Milestone 6: GUI (Tauri 2 + Svelte 5)

**Estimated additional disk usage:** ~2.5–3.8 GB (`gui/node_modules` + Svelte/Vite dist ~200–350 MB + Tauri 2 Rust crate dependencies compiled into `target/` ~2.2–3.4 GB). **Free-space gate:** check live free space before `npm install` and `cargo build` (with ~45 GB free, ~41 GB remains, well above 10 GB).  
**Sudo / host config changes:** None (`@tauri-apps/cli` installed locally in `gui/node_modules`, no global npm/sudo installs).

### Files to Create or Change
- Create: `src-tauri/Cargo.toml`, `src-tauri/tauri.conf.json`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json`
- Create: `src-tauri/src/main.rs`, `src-tauri/src/lib.rs`, `src-tauri/src/commands.rs` (Tauri IPC commands delegating directly to `archboat_core`, emitting streaming build/install events, zero polling thread when window hidden/closed)
- Create: `gui/package.json`, `gui/vite.config.ts`, `gui/tsconfig.json`, `gui/index.html`, `gui/src/main.ts`, `gui/src/App.svelte`
- Create: `gui/src/lib/api.ts` (typed Tauri `invoke` wrappers)
- Create: `gui/src/components/SetupWizard.svelte` (doctor checks + copyable `sudo` fixes + shared-folder picker enforcing canonical validation & sensitive warnings + create stream)
- Create: `gui/src/components/Dashboard.svelte` (Start/Stop/Enter Terminal/Update/Destroy with typed `"archboat-home"` volume confirmation modal + CPU/RAM/Disk gauges polled ONLY while window open)
- Create: `gui/src/components/AppsGrid.svelte` (app icons, Launch, Export toggle, NVIDIA Prime toggle)
- Create: `gui/src/components/PackagesView.svelte` (installed `pacman`+AUR lists, search, install/remove, mandatory scrollable `PKGBUILD`/`.install` modal before `makepkg`)
- Create: `gui/src/components/LogsView.svelte`, `gui/src/components/SettingsView.svelte` (memory, shm, max_snapshots, autostart toggle, shared folders, prominent Security Notice: not a sandbox & docker group = root-equivalent)
- Create: `crates/archboat-core/src/metrics.rs` (container `docker stats --no-stream` + volume/host `statvfs` disk parser)
- Modify: `Cargo.toml` (add `"src-tauri"` to workspace `members`), `crates/archboat-core/src/lib.rs` (export `pub mod metrics;`)

### Tasks (Ordered)
- [ ] **Task 6.1: Metrics parser (`crates/archboat-core/src/metrics.rs`)**
  - *Produces:* `ContainerMetrics { cpu_percent, mem_used_bytes, mem_limit_bytes, net_rx, net_tx }`, `DiskMetrics { host_free_bytes, host_total_bytes, docker_image_bytes, home_volume_bytes, snapshot_bytes }`, `parse_docker_stats_json(...)`.
  - Unit tests: `test_parse_docker_stats_formats` (`"1.25%"`, `"412.5MiB / 10GiB"` -> exact byte/percent values).
  - Run: `cargo test -p archboat-core metrics` -> pass.
- [ ] **Task 6.2: Tauri 2 backend scaffold (`src-tauri/`) & Workspace integration**
  - Check free disk space first (`df -h /`).
  - Expose commands (`get_doctor_report`, `get_status`, `get_metrics`, `lifecycle_action`, `list_apps`, `launch_app`, `toggle_app_export`, `toggle_app_prime`, `search_packages`, `install_pacman`, `remove_package`, `preview_aur`, `install_reviewed_aur`, `get_logs`, `get_config`, `save_config`, `set_autostart`).
  - Ensure window close exits process cleanly (no tray daemon, no background timer).
  - Run: `cargo check -p archboat-gui` -> compiles cleanly.
- [ ] **Task 6.3: Svelte 5 UI (`gui/`) & zero-idle-poll lifecycle**
  - Initialize `gui/` (`npm install`, `npm run check` / `svelte-check`, `npm run build`).
  - Verify `Dashboard.svelte` stops its polling `setInterval` on `onDestroy` and on window blur/visibility hidden (`document.visibilityState`), resuming on focus.
  - Display visible **Security Notice** in Setup Wizard and Settings ("ArchBoat is not a security sandbox; `docker` group access is equivalent to root on the host").
- [ ] **Task 6.4: End-to-end Tauri build & smoke launch**
  - Run `npm --prefix gui run build` and `cargo build -p archboat-gui`.
  - Launch GUI window briefly to verify WebKitGTK renders cleanly on Hyprland Wayland and verify zero `archboat-gui` background process remains after closing the window (`pgrep -fa archboat` empty).

### Tests & Exact Commands
```bash
df -h / /home
cargo test -p archboat-core metrics
npm --prefix gui run check
npm --prefix gui run build
cargo build -p archboat-gui
# After launching and closing GUI window:
pgrep -fa archboat || echo "No background archboat process running"
```

### Pass Criteria & Manual Checks
- **Pass criteria:** `metrics` tests pass, Svelte type-check & Vite build succeed, `archboat-gui` compiles and opens on Hyprland, no `archboat` background process remains when the GUI window is closed, and `archboat.sh` remains unmodified.
- **Manual check for user:** Click through all GUI views (Setup Wizard if triggered or Settings, Dashboard controls, CPU/RAM/Disk gauges, Apps Grid launch + Prime toggle, Package Manager search + AUR `PKGBUILD` review modal, Logs, Settings security notice & shared-folder validation rejecting `/home`/`/run`), close the window, and verify `pgrep -fa archboat` returns nothing.

---

## Milestone 7: Packaging (`PKGBUILD`, `README.md`, Uninstall Verification)

**Estimated additional disk usage:** ~100–300 MB (final release binaries & `makepkg` package tarball in `packaging/`). **Free-space gate:** checked before `makepkg`.  
**Sudo / host config changes (Optional / User-Approved if installing system-wide via `pacman -U`):**
- Installing built `.pkg.tar.zst`: `sudo pacman -U packaging/archboat-*.pkg.tar.zst` (user confirms before running).
- **Undo instructions:** `sudo pacman -Rns archboat` + follow README uninstall steps (targeted removal of `~/.config/archboat`, `~/.local/share/archboat`, `~/.config/systemd/user/archboat-container.service`, `~/.local/share/applications/archboat-*.desktop` with `X-ArchBoat-Managed=true`, and label-checked Docker resources; **never `docker prune`**).

### Files to Create or Change
- Create: `packaging/PKGBUILD` (builds `archboat` CLI and `archboat-gui` release binaries, installs `/usr/bin/archboat`, `/usr/bin/archboat-gui`, `/usr/share/applications/archboat.desktop`, `/usr/share/icons/hicolor/scalable/apps/archboat.svg`, license)
- Create: `packaging/archboat.desktop`, `packaging/archboat.svg`
- Create: `README.md` (overview, security notice—not a sandbox, `docker` group = root-equivalent—requirements, CLI + GUI usage, troubleshooting, complete label-safe uninstall instructions without `docker prune`)

### Tasks (Ordered)
- [ ] **Task 7.1: Assets, `packaging/PKGBUILD`, and `README.md`**
  - Write `packaging/archboat.desktop` (validating with `desktop-file-validate`) and clean `packaging/archboat.svg`.
  - Write `packaging/PKGBUILD` using local workspace source (`cargo build --release --locked` or offline/workspace build) and proper Arch `depends`/`optdepends`/`makedepends`.
  - Write `README.md` with clear security warning and exact targeted uninstall steps (explicitly prohibiting `docker prune` and instructing confirmation before `docker volume rm archboat-home`).
- [ ] **Task 7.2: Package build & validation check**
  - Check free space (`df -h /`).
  - Run `makepkg --printsrcinfo > /dev/null && makepkg -f` (without `-s` so no unattended `sudo pacman` is invoked; if any `makedepends` are missing, stop and ask user first) and inspect built archive contents (`tar -tf`).
  - Run full workspace regression test suite (`cargo test --workspace`).
  - Verify `git diff` / checksum of `archboat.sh` is untouched and `WinBoat` container/image remain untouched.

### Tests & Exact Commands
```bash
df -h / /home
desktop-file-validate packaging/archboat.desktop
(cd packaging && makepkg --printsrcinfo > /dev/null && makepkg -f)
tar -tf packaging/archboat-*.pkg.tar.zst
cargo test --workspace
diff -u /home/akash/Downloads/archboat.sh /home/akash/Projects/Arch-Boat/archboat.sh
docker ps -a && docker volume ls
```

### Pass Criteria & Manual Checks
- **Pass criteria:** `PKGBUILD` builds cleanly into `.pkg.tar.zst` containing `/usr/bin/archboat`, `/usr/bin/archboat-gui`, `.desktop`, and icon; `README.md` documents security notice and complete targeted uninstall; `cargo test --workspace` passes; `archboat.sh` matches `/home/akash/Downloads/archboat.sh` identically; `WinBoat` is untouched.
- **Manual check for user:** Review `README.md` and `packaging/PKGBUILD`, optionally approve `sudo pacman -U` to install system-wide and verify launching `ArchBoat` from your menu + walking through uninstall steps if desired.
