#!/bin/sh
# 在 server/ 下执行，测试进程只能连接本次创建的本地临时数据库。
set -eu
export CGO_ENABLED=0
export DESK_TEST_DRIVER="${1:-sqlite}"
case "$DESK_TEST_DRIVER" in
  sqlite) exec go test -count=1 ./... ;;
  postgres|mysql) ;;
  *) echo 'usage: sh scripts/test-db.sh [sqlite|postgres|mysql]' >&2; exit 2 ;;
esac
export DESK_TEST_PASSWORD="$(openssl rand -hex 16)"
export DESK_TEST_DATABASE="desk_test_$(openssl rand -hex 8)"
test "${#DESK_TEST_PASSWORD}" -eq 32 && test "${#DESK_TEST_DATABASE}" -eq 26 || exit 1
cid=
cleanup() { if [ -n "$cid" ]; then docker rm -fv "$cid" >/dev/null; fi; }
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
if [ "$DESK_TEST_DRIVER" = postgres ]; then
  port=5432
  cid=$(docker run -d --rm -p 127.0.0.1::5432 -e POSTGRES_USER=desk \
    -e POSTGRES_PASSWORD="$DESK_TEST_PASSWORD" -e POSTGRES_DB="$DESK_TEST_DATABASE" postgres:16-alpine)
  ready() { docker exec "$cid" pg_isready -h 127.0.0.1 -U desk -d "$DESK_TEST_DATABASE"; }
else
  port=3306
  cid=$(docker run -d --rm -p 127.0.0.1::3306 -e MYSQL_USER=desk -e MYSQL_RANDOM_ROOT_PASSWORD=yes \
    -e MYSQL_PASSWORD="$DESK_TEST_PASSWORD" -e MYSQL_DATABASE="$DESK_TEST_DATABASE" mysql:8.0)
  ready() { docker exec -e MYSQL_PWD="$DESK_TEST_PASSWORD" "$cid" mysql -h127.0.0.1 -udesk "$DESK_TEST_DATABASE" -e 'SELECT 1'; }
fi
export DESK_TEST_PORT="$(docker port "$cid" "$port/tcp" | sed 's/^127\.0\.0\.1://')"
remaining=90
until ready >/dev/null 2>&1; do
  remaining=$((remaining-1))
  if [ "$remaining" -le 0 ]; then echo "database readiness timeout" >&2; exit 1; fi
  sleep 1
done
go test -count=1 ./...
