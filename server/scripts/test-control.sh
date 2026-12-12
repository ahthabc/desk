#!/bin/sh
# 从仓库根目录执行。临时目录只用于本次试跑，服务端和客户端都在本机运行。
set -eu
umask 077
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/desk-control.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM
work=$(cd "$work" && pwd -P)
(cd server && CGO_ENABLED=0 go build -o "$work/" ./cmd/desk-server ./cmd/desk-smoke)
cargo build --quiet --locked --manifest-path core/Cargo.toml --bin desk-ticket-verify --target-dir "$work/target"
TMPDIR="$work" "$work/desk-smoke" "$work/desk-server" "$work/target/debug/desk-ticket-verify"
