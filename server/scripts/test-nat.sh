#!/bin/sh
# 从仓库根目录运行。仅在一次性 Linux 容器内创建网络命名空间。
set -eu
umask 077
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/desk-nat.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM
work=$(cd "$work" && pwd -P)

image=$(docker build -q - < server/scripts/Dockerfile.nat)
arch=$(docker image inspect --format '{{.Architecture}}' "$image")
mkdir -p "$work/bin" "$work/src/core/.cargo"
(cd server && CGO_ENABLED=0 GOOS=linux GOARCH="$arch" go build -o "$work/bin/" ./cmd/desk-server ./cmd/desk-smoke)

# 只复制构建输入，避免将宿主的工作区和 Cargo 凭据交给容器。
cp -R core/Cargo.lock core/Cargo.toml core/crates "$work/src/core/"
cp -R proto "$work/src/"
(
  cd "$work/src/core"
  if ! cargo vendor --locked vendor > .cargo/config.toml 2>"$work/vendor.log"; then
    cat "$work/vendor.log" >&2
    exit 1
  fi
)
docker run --rm --network none --user "$(id -u):$(id -g)" \
  -v "$work/src:/src:ro" -v "$work/bin:/bin-out" -w /src/core \
  -e CARGO_HOME=/tmp/cargo -e CARGO_TARGET_DIR=/tmp/target "$image" sh -ec '
    cargo build --quiet --offline --locked -p desk-net --example peer
    cp /tmp/target/debug/examples/peer /bin-out/peer
  '

# 具有额外权限的容器只能看到只读的测试程序和实验脚本。
cp server/scripts/nat-lab.sh "$work/bin/"
docker run --rm --network none --cap-add NET_ADMIN --cap-add SYS_ADMIN \
  -v "$work/bin:/lab:ro" "$image" sh /lab/nat-lab.sh
