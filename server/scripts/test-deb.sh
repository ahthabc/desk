#!/bin/sh
# 安装和入网仅发生在隔离的、无宿主网络和桌面挂载的临时容器内。
set -eu
umask 077
cd "$(dirname "$0")/../.."
test "$#" = 1 && test -f "$1" || { echo "usage: $0 /path/to/desk.deb" >&2; exit 2; }
work=$(mktemp -d "${TMPDIR:-/tmp}/desk-deb.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM
work=$(cd "$work" && pwd -P)
cp "$1" "$work/desk.deb"
cp server/scripts/deb-login.sh "$work/login.sh"
image=$(docker build -q - < server/scripts/Dockerfile.deb-accept)
arch=$(docker image inspect --format '{{.Architecture}}' "$image")
(
  cd server
  export CGO_ENABLED=0 GOOS=linux GOARCH="$arch"
  go build -o "$work/desk-server" ./cmd/desk-server
  go test -tags desk_deb_accept -c -o "$work/test-deb" ./cmd/desk-smoke
)
docker run --rm --network none --security-opt no-new-privileges -v "$work:/check:ro" \
  -e DESK_DISPOSABLE=1 "$image" sh -ec '
    dpkg -i /check/desk.deb
    test -x /usr/lib/desk/desk-app
    test -x /usr/bin/desk-agent
    systemctl is-enabled desk-agent.service
    systemctl --global is-enabled desk-worker.service
    # Check the plugin in the runner process, where the GTK engine is
    # already loaded via RUNPATH. Only the AOT and FFI libraries use dlopen.
    for bin in /usr/lib/desk/desk-app /usr/bin/desk-agent /usr/lib/desk/lib/libapp.so /usr/lib/desk/lib/libdesk_ffi.so; do
      ldd "$bin" > /tmp/desk-libs
      if grep "not found" /tmp/desk-libs; then exit 1; fi
    done
    /check/test-deb -test.run "^TestInstalledAgent$" -test.v -test.timeout=60s
    test -n "$(fc-list :lang=zh-cn family)"
    sh /check/login.sh
    dpkg -r desk
    test ! -e /usr/bin/desk-agent
    test ! -L /etc/systemd/system/multi-user.target.wants/desk-agent.service
    test ! -L /etc/systemd/user/graphical-session.target.wants/desk-worker.service
  '
