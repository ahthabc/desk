#!/bin/sh
# 本机双进程端到端测试，不改路由和防火墙。
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/desk-session.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM
work=$(cd "$work" && pwd -P)
unset DESK_NAT DESK_SMOKE_NO_DIRECT
(cd server && CGO_ENABLED=0 go build -o "$work/" ./cmd/desk-server ./cmd/desk-smoke)
cd core
cargo build --locked -p desk-session --example desktop --target-dir "${CARGO_TARGET_DIR:-target}"
for mode in direct relay view pause revoke pause-revoke switch reconnect; do
  "$work/desk-smoke" --desktop "$mode" "$work/desk-server" "${CARGO_TARGET_DIR:-target}/debug/examples/desktop"
done
