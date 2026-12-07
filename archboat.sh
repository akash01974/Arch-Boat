#!/usr/bin/env bash
# archboat: persistent Arch Linux desktop-app container
# Usage: ./archboat.sh {create|enter|stop|destroy}
set -euo pipefail

NAME=archboat
STATE="$HOME/.local/share/$NAME"
RT="${XDG_RUNTIME_DIR:?run this from your desktop session, without sudo}"

[[ $EUID -ne 0 ]] || { echo "Run as your normal user, not root." >&2; exit 1; }

refresh_xauth() {
  mkdir -p "$STATE/x"
  if [[ -f "${XAUTHORITY:-}" ]]; then
    install -m 600 "$XAUTHORITY" "$STATE/x/auth"
  fi
}

build() {
  docker build --pull -t "$NAME" --build-arg UID="$(id -u)" --build-arg GID="$(id -g)" - <<'EOF'
FROM archlinux:latest
ARG UID
ARG GID
RUN pacman -Syu --noconfirm --needed base-devel git sudo mesa vulkan-intel \
    intel-media-driver vulkan-icd-loader libpulse noto-fonts xdg-utils
RUN groupadd -g $GID dev && useradd -m -u $UID -g $GID -s /bin/bash dev \
 && echo 'dev ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/dev \
 && install -d -m 700 -o dev -g dev /tmp/runtime
RUN printf '%s\n' '#!/bin/sh' \
    'exec env __NV_PRIME_RENDER_OFFLOAD=1 __GLX_VENDOR_LIBRARY_NAME=nvidia __VK_LAYER_NV_optimus=NVIDIA_only "$@"' \
    > /usr/local/bin/prime && chmod +x /usr/local/bin/prime
USER dev
WORKDIR /home/dev
CMD ["sleep", "infinity"]
EOF
}

create() {
  build
  refresh_xauth
  local args=(
    --name "$NAME" --hostname "$(uname -n)" --init
    --gpus all -e NVIDIA_DRIVER_CAPABILITIES=all
    --device /dev/dri
    --memory 10g --shm-size 2g
    -v "$NAME-home:/home/dev"
    -e XDG_RUNTIME_DIR=/tmp/runtime
  )
  for node in /dev/dri/*; do
    [[ -c $node ]] && args+=(--group-add "$(stat -c %g "$node")")
  done
  if [[ -S "$RT/${WAYLAND_DISPLAY:-none}" ]]; then
    args+=(-v "$RT/$WAYLAND_DISPLAY:/tmp/runtime/wayland-0" -e WAYLAND_DISPLAY=wayland-0)
  fi
  if [[ -n "${DISPLAY:-}" ]]; then
    args+=(-v /tmp/.X11-unix:/tmp/.X11-unix -v "$STATE/x:/tmp/xauth:ro")
  fi
  if [[ -S "$RT/pulse/native" ]]; then
    args+=(-v "$RT/pulse/native:/tmp/runtime/pulse" -e PULSE_SERVER=unix:/tmp/runtime/pulse)
  fi
  docker run -d "${args[@]}" "$NAME"
  echo "Created. Run: $0 enter"
}

enter() {
  refresh_xauth
  docker start "$NAME" >/dev/null
  docker exec -it -e DISPLAY="${DISPLAY:-}" -e XAUTHORITY=/tmp/xauth/auth "$NAME" bash -l
}

case "${1:-}" in
  create)  create ;;
  enter)   enter ;;
  stop)    docker stop "$NAME" ;;
  destroy) docker rm -f "$NAME" ;;  # keeps the home volume
  *) echo "Usage: $0 {create|enter|stop|destroy}"; exit 1 ;;
esac
