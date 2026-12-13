#!/bin/sh
# Run a disposable control plane against the Dart FFI client and synthetic agent.
set -eu
umask 077
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/desk-client.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM
work=$(cd "$work" && pwd -P)
unset DESK_NAT DESK_SMOKE_NO_DIRECT
case "${1:-}" in
  "") profile=debug; modes="direct relay view" ;;
  --motion) profile=release; modes=motion ;;
  *) echo "usage: $0 [--motion]" >&2; exit 2 ;;
esac
"${CXX:-c++}" -std=c++17 -Wall -Wextra -Werror app/native/rgba_frame_test.cc -o "$work/rgba-test"
"$work/rgba-test"
(cd server && CGO_ENABLED=0 go build -o "$work/" ./cmd/desk-server ./cmd/desk-smoke)
case $(uname) in
  Darwin) lib=libdesk_ffi.dylib ;;
  Linux) lib=libdesk_ffi.so ;;
  *) echo 'Run this smoke harness on macOS or Linux' >&2; exit 1 ;;
esac
(cd core && if [ "$profile" = release ]; then set -- --release; else set --; fi
  cargo build --locked "$@" -p desk-ffi --lib && cargo build --locked "$@" -p desk-session --example desktop)
target=$(cd core && cd "${CARGO_TARGET_DIR:-target}/$profile" && pwd -P)
# Optionally re-run against the library extracted from a trusted local installer.
export DESK_TEST_LIB="${DESK_CLIENT_TEST_LIBRARY:-$target/$lib}"
case "$DESK_TEST_LIB" in
  /*) test -f "$DESK_TEST_LIB" || { echo "Missing test library" >&2; exit 1; } ;;
  *) echo "Expected an absolute test library path" >&2; exit 1 ;;
esac
(cd app && flutter pub get --enforce-lockfile)
if [ "$profile" = release ]; then
  export DESK_TEST_BGRA="$work/motion.bgra"
  ffmpeg -nostdin -loglevel error -f lavfi -i testsrc2=size=1920x1080:rate=30 \
    -frames:v 30 -pix_fmt bgra -f rawvideo "$DESK_TEST_BGRA"
else
  (cd app && flutter analyze --no-pub && flutter test --no-pub --reporter expanded)
fi
export DESK_CLIENT_PROBE="$PWD/app/tool/probe.dart"
cat >"$work/probe" <<'EOF'
#!/bin/sh
exec dart "$DESK_CLIENT_PROBE"
EOF
chmod +x "$work/probe"
for mode in $modes; do
  "$work/desk-smoke" --client "$mode" "$work/desk-server" "$target/examples/desktop" "$work/probe"
done
