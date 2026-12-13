#!/bin/sh
# 仅在无网络、无宿主桌面挂载的容器里运行 X11 采集和输入测试。
set -eu
umask 077
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/desk-desktop.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM
work=$(cd "$work" && pwd -P)

image=$(docker build -q - < server/scripts/Dockerfile.desktop)
# 镜像构建不接收仓库上下文。运行时只读挂载源码与锁定的依赖。
mkdir -p "$work/src/core/.cargo"
cp -R core/Cargo.lock core/Cargo.toml core/crates "$work/src/core/"
cp -R proto "$work/src/"
(
  cd "$work/src/core"
  if ! cargo vendor --locked vendor > .cargo/config.toml 2>"$work/vendor.log"; then
    cat "$work/vendor.log" >&2
    exit 1
  fi
)
docker run --rm --network none --cap-drop ALL --security-opt no-new-privileges \
  --user "$(id -u):$(id -g)" --read-only --tmpfs /tmp:exec,nosuid,nodev,size=2g \
  -v "$work/src:/src:ro" -w /src/core -e HOME=/tmp \
  -e CARGO_HOME=/tmp/cargo -e CARGO_TARGET_DIR=/tmp/target \
  -e CARGO_INCREMENTAL=0 -e CARGO_PROFILE_DEV_DEBUG=0 -e CARGO_PROFILE_TEST_DEBUG=0 \
  "$image" sh -ec '
    cargo build --workspace --locked --offline
    DESK_TEST_XVFB=1 xvfb-run -n 99 -s "-screen 0 800x600x24 -nolisten tcp" \
      cargo test --locked --offline -p desk-capture -p desk-input --lib -- xvfb --ignored --test-threads=1
    cargo test --workspace --locked --offline --no-fail-fast
  '
