#!/bin/sh
# End-to-end test in Docker: server + agent + Postgres + MariaDB + SQLite.
# Covers full/incremental backup, DB dumps, retention (15 runs -> 14 kept), restore to an
# alternate path with hash comparison, DB reload, downloads, verification and the DR CLI.
#   IMAGE=rbackup:test sh scripts/test-integration.sh
# Runs the checks from a helper container so it works the same on CI runners and Docker Desktop.
set -eu
IMAGE=${IMAGE:-rbackup:test}
P=rbit$$
NET=$P-net
cleanup() {
  docker rm -f $P-server $P-agent $P-pg $P-mdb $P-mail >/dev/null 2>&1 || true
  docker network rm $NET >/dev/null 2>&1 || true
}
[ "${KEEP:-}" = 1 ] || trap cleanup EXIT
cleanup

docker network create $NET >/dev/null
docker run -d --name $P-pg --network $NET -e POSTGRES_PASSWORD=pgpw -e POSTGRES_USER=app postgres:16-alpine >/dev/null
docker run -d --name $P-mdb --network $NET -e MARIADB_ROOT_PASSWORD=mdbpw mariadb:11 >/dev/null
docker run -d --name $P-mail --network $NET axllent/mailpit:latest >/dev/null
docker run -d --name $P-server --network $NET -e RBACKUP_ADMIN_PASSWORD=admin-pass-123 -e RBACKUP_LISTEN=0.0.0.0:8470 "$IMAGE" >/dev/null
# The agent needs the docker CLI (DB detection) and runs as root like on a real host.
docker run -d --name $P-agent --network $NET --user 0 -v /var/run/docker.sock:/var/run/docker.sock \
  --entrypoint sh "$IMAGE" -c 'apk add -q docker-cli >/dev/null && sleep infinity' >/dev/null

echo "waiting for databases"
for i in $(seq 60); do
  docker exec $P-pg pg_isready -U app >/dev/null 2>&1 && docker exec $P-mdb mariadb -uroot -pmdbpw -e 'select 1' >/dev/null 2>&1 && break
  sleep 2
done
docker exec $P-pg psql -U app -d app -c "CREATE TABLE t(x int); INSERT INTO t VALUES (1),(2),(3);" >/dev/null
docker exec $P-mdb mariadb -uroot -pmdbpw -e "CREATE DATABASE shop; CREATE TABLE shop.items(id int); INSERT INTO shop.items VALUES (7),(8);"

# Test data inside the agent: files, a symlink, a live SQLite DB in WAL mode.
docker exec $P-agent sh -c '
  until command -v docker >/dev/null; do sleep 1; done
  apk add -q sqlite >/dev/null
  mkdir -p /testdata/sub /testdata/empty
  head -c 5000000 /dev/urandom > /testdata/big.bin
  echo hello > /testdata/sub/hello.txt
  ln -s sub/hello.txt /testdata/link
  sqlite3 /testdata/app.db "PRAGMA journal_mode=WAL; CREATE TABLE k(v); INSERT INTO k VALUES (42);" >/dev/null
  echo ready'

TOKEN=$(docker exec $P-server rbackup host-add testhost)
docker exec $P-agent rbackup enroll http://$P-server:8470 "$TOKEN"
# Restart loop like systemd (Restart=always): self-update and rollback rely on it.
docker exec -d $P-agent sh -c 'while true; do rbackup agent >>/var/log/agent.log 2>&1; sleep 1; done'

docker run --rm -i --network $NET -e S=http://$P-server:8470 alpine:3.22 sh -s <<'CHECK'
set -eu
apk add -q curl jq >/dev/null
J=/tmp/jar
api() { m=$1; u=$2; shift 2; curl -fsS -b $J -c $J -X "$m" -H 'x-rbackup: 1' -H 'Content-Type: application/json' "$S$u" "$@"; }
fail() { echo "FAIL: $*"; exit 1; }
until curl -fsS $S/healthz >/dev/null 2>&1; do sleep 1; done
api POST /api/login -d '{"user":"admin","pass":"admin-pass-123"}' >/dev/null

wait_job() {
  for i in $(seq 300); do
    st=$(api GET /api/jobs/$1 | jq -r .status)
    case $st in queued|running) sleep 2;; *) echo "$st"; return;; esac
  done
  echo timeout
}
run_backup() {
  id=$(api POST /api/hosts/testhost/run -d "{\"full\":$1}" | jq .job)
  st=$(wait_job $id)
  # Warnings mean a database was not captured consistently: that is a failure here.
  if [ "$st" != success ]; then api GET /api/jobs/$id | jq -r '.error, .result, .log' | tail -40; fail "backup $id: $st"; fi
  echo "$id"
}
# Only back up the test data (the container root would be large and slow).
api PUT /api/hosts/testhost -d '{"schedule":"","tz":"","includes":["/testdata"],"excludes":[],"stop_services":[],"retention":14,"full_day":0,"paused":false}' >/dev/null

echo "== full backup"
J1=$(run_backup true)
SNAP=$(api GET /api/jobs/$J1 | jq -r '.result | fromjson | .snapshot')
api GET /api/jobs/$J1 | jq -r .log | grep -q "dumped .*pg.*postgres" || fail "postgres not dumped"
api GET /api/jobs/$J1 | jq -r .log | grep -q "dumped .*mdb.*mysql" || fail "mariadb not dumped"
api GET /api/jobs/$J1 | jq -r .log | grep -q "SQLite databases copied" || fail "sqlite not copied via backup API"
INFO=$(api GET /api/snapshots/testhost/$SNAP)
[ "$(echo "$INFO" | jq '.dbs | length')" -ge 2 ] || fail "expected >=2 db dumps"
api GET "/api/snapshots/testhost/$SNAP/ls?path=/testdata" | jq -e '.items | map(.path) | index("/testdata/app.db")' >/dev/null || fail "app.db missing"

echo "== incremental backups (retention 14)"
for i in $(seq 15); do run_backup false >/dev/null; done
N=$(api GET /api/hosts/testhost/snapshots | jq length)
[ "$N" = 14 ] || fail "expected 14 restore points, got $N"
LAST=$(api GET /api/hosts/testhost/snapshots | jq -r '.[0].id')
api GET /api/hosts/testhost/snapshots | jq -e '.[0].kind == "incremental"' >/dev/null || fail "latest is not incremental"
NEWB=$(api GET /api/hosts/testhost/snapshots | jq '.[0].bytes_new')
echo "incremental uploaded $NEWB new bytes"

echo "== search, download tar.zst + zip"
api GET "/api/snapshots/testhost/$LAST/search?q=hello" | jq -e '.items | length >= 1' >/dev/null || fail search
curl -fsS -b $J "$S/api/snapshots/testhost/$LAST/download?path=/testdata" -o /tmp/d.tar.zst
[ "$(stat -c %s /tmp/d.tar.zst)" -gt 4000000 ] || fail "tar.zst too small"
curl -fsS -b $J "$S/api/snapshots/testhost/$LAST/download?path=/testdata&fmt=zip" -o /tmp/d.zip
unzip -l /tmp/d.zip | grep -q sub/hello.txt || fail "zip content"
curl -fsS -b $J "$S/api/snapshots/testhost/$LAST/download?path=/testdata/sub/hello.txt" | grep -q hello || fail "single file download"

echo "== diff"
api GET "/api/snapshots/testhost/$LAST/diff?other=$(api GET /api/hosts/testhost/snapshots | jq -r '.[1].id')" | jq -e '.counts' >/dev/null || fail diff

echo "== restore to alternate path"
R=$(api POST /api/restore -d "{\"host\":\"testhost\",\"snapshot\":\"$LAST\",\"paths\":[\"/testdata\"],\"target_host\":\"testhost\",\"target_path\":\"/restore\",\"overwrite\":\"skip\"}" | jq .job)
[ "$(wait_job $R)" = success ] || { api GET /api/jobs/$R | jq -r .log; fail restore; }


echo "== verify + test restore"
api POST /api/health/verify -d '{"full":true}' >/dev/null
sleep 5
for i in $(seq 60); do
  M=$(api GET /api/health | jq -r '.maintenance[0].status')
  [ "$M" = running ] || break; sleep 2
done
[ "$M" = success ] || { api GET /api/health | jq .maintenance[0]; fail "maintenance $M"; }
api GET /api/health | jq -e '.test_restores[0].verify | startswith("ok")' >/dev/null || fail "test restore not ok"
echo "LAST=$LAST"
CHECK
echo "API checks passed"

# Restored files must be byte-identical; the SQLite copy must contain the WAL data.
docker exec $P-agent sh -c '
  set -e
  cd /testdata && find . -type f ! -name "app.db*" -exec sha256sum {} + | sort > /tmp/a
  cd /restore/testdata && find . -type f ! -name "app.db*" -exec sha256sum {} + | sort > /tmp/b
  diff /tmp/a /tmp/b
  [ "$(readlink /restore/testdata/link)" = sub/hello.txt ]
  [ "$(sqlite3 /restore/testdata/app.db "select v from k")" = 42 ]
  [ ! -e /restore/testdata/app.db-wal ]'
echo "restore content identical"

# DB reload: drop the table, load the dump, table is back.
docker exec $P-pg psql -U app -d app -c "DROP TABLE t;" >/dev/null || true
sleep 1
docker run --rm -i --network $NET -e S=http://$P-server:8470 -e P=$P alpine:3.22 sh -s <<'CHECK'
set -eu
apk add -q curl jq >/dev/null
J=/tmp/jar
api() { m=$1; u=$2; shift 2; curl -fsS -b $J -c $J -X "$m" -H 'x-rbackup: 1' -H 'Content-Type: application/json' "$S$u" "$@"; }
api POST /api/login -d '{"user":"admin","pass":"admin-pass-123"}' >/dev/null
LAST=$(api GET /api/hosts/testhost/snapshots | jq -r '.[0].id')
# only our own container: other Postgres containers on the Docker host are backed up too
DUMP="/_db/$P-pg/postgres.sql"
CT=$(echo "$DUMP" | cut -d/ -f3)
echo "dump=$DUMP ct=$CT"; curl -sS -b $J -X POST -H "x-rbackup: 1" -H "Content-Type: application/json" "$S/api/dbrestore" -d "{\"host\":\"testhost\",\"snapshot\":\"$LAST\",\"path\":\"$DUMP\",\"target_host\":\"testhost\",\"container\":\"$CT\",\"confirm\":\"testhost/$CT\"}" | tee /tmp/r; echo; D=$(jq .job /tmp/r)
for i in $(seq 120); do st=$(api GET /api/jobs/$D | jq -r .status); case $st in queued|running) sleep 2;; *) break;; esac; done
[ "$st" = success ] || { api GET /api/jobs/$D | jq -r '.error, .log'; echo "FAIL dbrestore $st"; exit 1; }
CHECK
[ "$(docker exec $P-pg psql -U app -d app -tAc 'select count(*) from t')" = 3 ] || { echo "FAIL: table not restored"; exit 1; }
echo "database reload ok"

# Live SQLite in WAL mode: a write that only lands in the -wal file leaves the main file's
# mtime/ctime unchanged. The next incremental must still capture it.
docker exec -d $P-agent sh -c '(echo "INSERT INTO k VALUES (43);"; sleep 300) | sqlite3 /testdata/app.db'
sleep 3
docker exec $P-agent sh -c 'test -s /testdata/app.db-wal' || { echo "FAIL: test setup, no WAL content"; exit 1; }
docker run --rm -i --network $NET -e S=http://$P-server:8470 alpine:3.22 sh -s <<'CHECK'
set -eu
apk add -q curl jq >/dev/null
J=/tmp/jar
api() { m=$1; u=$2; shift 2; curl -fsS -b $J -c $J -X "$m" -H 'x-rbackup: 1' -H 'Content-Type: application/json' "$S$u" "$@"; }
wait_job() { for i in $(seq 150); do st=$(api GET /api/jobs/$1 | jq -r .status); case $st in queued|running) sleep 2;; *) echo $st; return;; esac; done; }
api POST /api/login -d '{"user":"admin","pass":"admin-pass-123"}' >/dev/null
B=$(api POST /api/hosts/testhost/run -d '{"full":false}' | jq .job)
[ "$(wait_job $B)" = success ] || { api GET /api/jobs/$B | jq -r '.result, .log'; echo "FAIL wal incremental"; exit 1; }
LAST=$(api GET /api/hosts/testhost/snapshots | jq -r '.[0].id')
R=$(api POST /api/restore -d "{\"host\":\"testhost\",\"snapshot\":\"$LAST\",\"paths\":[\"/testdata/app.db\"],\"target_host\":\"testhost\",\"target_path\":\"/restore2\",\"overwrite\":\"skip\"}" | jq .job)
[ "$(wait_job $R)" = success ] || { echo "FAIL wal restore"; exit 1; }
CHECK
[ "$(docker exec $P-agent sqlite3 /restore2/testdata/app.db 'select count(*) from k')" = 2 ] || { echo "FAIL: WAL write missing from incremental"; exit 1; }
docker exec $P-agent sh -c '[ ! -e /restore2/testdata/app.db-wal ]' || { echo "FAIL: stale WAL restored"; exit 1; }
echo "live SQLite WAL captured by incremental"

# E-mail alerts through a real SMTP server (mailpit): test mail and a failed-job alert.
docker run --rm -i --network $NET -e S=http://$P-server:8470 -e M=http://$P-mail:8025 -e MAILHOST=$P-mail alpine:3.22 sh -s <<'CHECK'
set -eu
apk add -q curl jq >/dev/null
J=/tmp/jar
api() { m=$1; u=$2; shift 2; curl -fsS -b $J -c $J -X "$m" -H 'x-rbackup: 1' -H 'Content-Type: application/json' "$S$u" "$@"; }
api POST /api/login -d '{"user":"admin","pass":"admin-pass-123"}' >/dev/null
api PUT /api/settings -d "{\"smtp_host\":\"$MAILHOST\",\"smtp_port\":\"1025\",\"smtp_tls\":\"none\",\"smtp_from\":\"rbackup@test.local\",\"smtp_to\":\"ops@test.local\"}" >/dev/null
api POST /api/settings/test-mail >/dev/null
LAST=$(api GET /api/hosts/testhost/snapshots | jq -r '.[0].id')
DUMP=$(api GET /api/snapshots/testhost/$LAST | jq -r '.dbs[0].path')
D=$(api POST /api/dbrestore -d "{\"host\":\"testhost\",\"snapshot\":\"$LAST\",\"path\":\"$DUMP\",\"target_host\":\"testhost\",\"container\":\"no-such-container\",\"confirm\":\"testhost/no-such-container\"}" | jq .job)
for i in $(seq 60); do st=$(api GET /api/jobs/$D | jq -r .status); case $st in queued|running) sleep 2;; *) break;; esac; done
[ "$st" = failed ] || { echo "FAIL: expected failed job, got $st"; exit 1; }
for i in $(seq 30); do n=$(curl -fsS $M/api/v1/messages | jq '.total'); [ "$n" -ge 2 ] && break; sleep 1; done
curl -fsS $M/api/v1/messages | jq -r '.messages[].Subject'
curl -fsS $M/api/v1/messages | jq -e '[.messages[].Subject] | any(test("test mail")) and any(test("FAILED"))' >/dev/null || { echo "FAIL: alert mails missing"; exit 1; }
CHECK
echo "e-mail alerts delivered"

# Agent lifecycle: health report, signed self-update, refused broken update, key rotation.
docker exec -u 0 $P-server sh -c 'cp /usr/local/share/rbackup/rbackup-x86_64 /tmp/good-agent'
docker run --rm -i --network $NET -e S=http://$P-server:8470 alpine:3.22 sh -s <<'CHECK'
set -eu
apk add -q curl jq >/dev/null
J=/tmp/jar
api() { m=$1; u=$2; shift 2; curl -fsS -b $J -c $J -X "$m" -H 'x-rbackup: 1' -H 'Content-Type: application/json' "$S$u" "$@"; }
wait_job() { for i in $(seq 150); do st=$(api GET /api/jobs/$1 | jq -r .status); case $st in queued|running) sleep 2;; *) echo $st; return;; esac; done; echo timeout; }
api POST /api/login -d '{"user":"admin","pass":"admin-pass-123"}' >/dev/null
api GET /api/hosts/testhost | jq -e '.health.kernel != "" and .health.disk_total > 0 and (.health.skew | fabs) < 30' >/dev/null || { api GET /api/hosts/testhost | jq .health; echo "FAIL: agent health"; exit 1; }
U=$(api POST /api/hosts/testhost/update-agent | jq .job)
[ "$(wait_job $U)" = success ] || { api GET /api/jobs/$U | jq -r '.error, .log'; echo "FAIL: signed update"; exit 1; }
api GET /api/jobs/$U | jq -r .log | grep -q "signature ok" || { echo "FAIL: signature not checked"; exit 1; }
echo "signed self-update ok"
CHECK
# The restarted agent confirms the update (probation state and old binary removed).
for i in $(seq 30); do docker exec $P-agent test -e /var/lib/rbackup/update.json || break; sleep 2; done
docker exec $P-agent sh -c '! test -e /var/lib/rbackup/update.json && ! test -e /usr/local/bin/rbackup.old' || { echo "FAIL: update not confirmed"; docker exec $P-agent tail -20 /var/log/agent.log; exit 1; }
# A binary that runs "version" but cannot start the agent must not replace the agent.
docker exec -u 0 $P-server sh -c 'f=/usr/local/share/rbackup/rbackup-x86_64; printf "#!/bin/sh\n[ \"\$1\" = version ] && echo 9.9.9 && exit 0\nexit 1\n" > $f; head -c 1500000 /dev/zero | tr "\0" "#" >> $f; chmod 755 $f'
OLDKEY=$(docker exec $P-agent sh -c 'cat /etc/rbackup/agent.json' | sed -n 's/.*"key": *"\([0-9a-f]*\)".*/\1/p')
docker run --rm -i --network $NET -e S=http://$P-server:8470 -e OLDKEY="$OLDKEY" alpine:3.22 sh -s <<'CHECK'
set -eu
apk add -q curl jq >/dev/null
J=/tmp/jar
api() { m=$1; u=$2; shift 2; curl -fsS -b $J -c $J -X "$m" -H 'x-rbackup: 1' -H 'Content-Type: application/json' "$S$u" "$@"; }
wait_job() { for i in $(seq 150); do st=$(api GET /api/jobs/$1 | jq -r .status); case $st in queued|running) sleep 2;; *) echo $st; return;; esac; done; echo timeout; }
api POST /api/login -d '{"user":"admin","pass":"admin-pass-123"}' >/dev/null
U=$(api POST /api/hosts/testhost/update-agent | jq .job)
[ "$(wait_job $U)" = failed ] || { echo "FAIL: broken update was installed"; exit 1; }
api GET /api/jobs/$U | jq -r .error | grep -q "start check" || { api GET /api/jobs/$U | jq -r .error; echo "FAIL: wrong update error"; exit 1; }
echo "broken update refused"
R=$(api POST /api/hosts/testhost/rotate-key | jq .job)
[ "$(wait_job $R)" = success ] || { api GET /api/jobs/$R | jq -r '.error, .log'; echo "FAIL: key rotation"; exit 1; }
code=$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $OLDKEY" "$S/api/agent/poll?probation=true")
[ "$code" = 401 ] || { echo "FAIL: old agent key still accepted ($code)"; exit 1; }
B=$(api POST /api/hosts/testhost/run -d '{"full":false}' | jq .job)
[ "$(wait_job $B)" = success ] || { echo "FAIL: backup after key rotation"; exit 1; }
echo "key rotation ok"
CHECK
docker exec -u 0 $P-server sh -c 'cp /tmp/good-agent /usr/local/share/rbackup/rbackup-x86_64'
docker exec $P-agent rbackup version | grep -q "^[0-9]" || { echo "FAIL: agent binary damaged"; exit 1; }
echo "agent lifecycle ok"

# Disaster recovery: restore straight from the repo with only the key.
docker exec $P-server sh -c '
  set -e
  rbackup dr-list /data/repo /data/keys/repo.key testhost | tail -1
  id=$(rbackup dr-list /data/repo /data/keys/repo.key testhost | tail -1 | cut -f2)
  rbackup dr-restore /data/repo /data/keys/repo.key testhost "$id" /testdata/sub /tmp/dr
  grep -q hello /tmp/dr/testdata/sub/hello.txt'
echo "DR restore ok"

# Browser tests of the web UI (wizards, grid, roles) against this environment.
here=$(cd "$(dirname "$0")/.." && (pwd -W 2>/dev/null || pwd))
MSYS_NO_PATHCONV=1 docker run --rm --network $NET --ipc=host -v "$here/tests/ui:/src:ro" -e BASE_URL=http://$P-server:8470 \
  mcr.microsoft.com/playwright:v1.64.1-noble sh -c 'cp -r /src /ui && cd /ui && npm ci --silent --no-audit --no-fund && npx playwright test'
echo "UI tests passed"
echo "ALL INTEGRATION TESTS PASSED"
