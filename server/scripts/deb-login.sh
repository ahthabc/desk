#!/bin/sh
# Run only inside the disposable test-deb.sh container. No host CA changes.
set -eu
umask 077
test -e /.dockerenv && test "$DESK_DISPOSABLE" = 1 || exit 1
if [ "$(id -u)" = 0 ]; then
  mkdir /tmp/test-tls
  cd /tmp/test-tls
  openssl req -nodes -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -days 1 \
   -keyout ca.key -out /usr/local/share/ca-certificates/desk-test.crt -config /dev/null -subj /CN=Desk-Temporary \
   -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign,cRLSign
  openssl req -nodes -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -keyout key.pem -out server.csr -config /dev/null -subj /CN=localhost
  printf '%s\n' 'subjectAltName=IP:127.0.0.1' 'extendedKeyUsage=serverAuth' > extensions
  openssl x509 -req -in server.csr -CA /usr/local/share/ca-certificates/desk-test.crt -CAkey ca.key -days 1 -out cert.pem -extfile extensions
  chmod 755 /tmp/test-tls
  chmod 644 cert.pem
  chown nobody key.pem
  chmod 644 /usr/local/share/ca-certificates/desk-test.crt
  umask 022
  update-ca-certificates >/dev/null
  install -d -m 700 -o nobody /tmp/desk-home
  install -m 755 /check/desk-server /tmp/desk-server
  install -m 755 /check/login.sh /tmp/login.sh
  exec runuser -u nobody -- env HOME=/tmp/desk-home timeout 60 xvfb-run -a \
    -s "-screen 0 1280x720x24 -nolisten tcp" dbus-run-session -- sh /tmp/login.sh
fi

cd "$HOME"
export XDG_RUNTIME_DIR="$HOME/run" GDK_BACKEND=x11 LIBGL_ALWAYS_SOFTWARE=1
mkdir -p "$XDG_RUNTIME_DIR"
openssl rand -hex 24 | gnome-keyring-daemon --unlock --components=secrets >/dev/null
cp /tmp/test-tls/key.pem /tmp/test-tls/cert.pem .
cat >desk.yaml <<CONFIG
origin: https://127.0.0.1:8443
listen: 127.0.0.1:8443
tls: {cert: "$PWD/cert.pem", key: "$PWD/key.pem"}
data_dir: "$PWD/data"
require_totp: false
CONFIG
password=$(openssl rand -hex 12)
printf '%s\n' "$password" | /tmp/desk-server admin init -config desk.yaml
/tmp/desk-server serve -config desk.yaml &
server=$!
trap 'kill "$server"' EXIT
launch() {
  /usr/lib/desk/desk-app &
  app=$!
  win=$(timeout 15 xdotool search --sync --onlyvisible --name "^desk-app$" | head -n 1)
  test -n "$win"
  xdotool windowfocus "$win"
  sleep 1
}
# Input is confined to the disposable Xvfb display at 1280x720.
field() {
  xdotool mousemove --window "$win" 885 "$1" click 1
  xdotool type --delay 45 --file -
  sleep 0.3
}
verify() {
  python3 - "$1" <<'PY'
import sqlite3, sys, time
db = sqlite3.connect("file:data/desk.db?mode=ro", uri=True)
for _ in range(100):
    rows = db.execute("select count(*),sum(revoked) from refresh_tokens where client='desktop'").fetchone()
    if rows == (int(sys.argv[1]), int(sys.argv[1])-1):
        break
    time.sleep(.1)
else:
    raise SystemExit(f"Unexpected login/rotation counts {rows}")
PY
  sleep 1
  kill "$app"
  wait "$app" 2>/dev/null || :
}
launch
printf %s https://127.0.0.1:8443 | field 276
printf %s admin | field 366
printf %s "$password" | field 456
unset password
xdotool key Return
verify 1
echo "Installed desk-app OK: login"
launch
verify 2
echo "Installed desk-app OK: Secret Service restore and token rotation"
