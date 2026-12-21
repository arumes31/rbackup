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
  docker rm -f $P-server $P-agent $P-pg $P-mdb $P-mail $P-cli $P-s3 $P-pgr rbackup-pitr-$P-pg rbackup-pitr-$P-mdb >/dev/null 2>&1 || true
  docker run --rm -v /var/lib/rbackup/pitr:/p alpine:3.22 rm -rf /p/$P-pg /p/$P-mdb >/dev/null 2>&1 || true
  docker network rm $NET >/dev/null 2>&1 || true
}
[ "${KEEP:-}" = 1 ] || trap cleanup EXIT
cleanup

docker network create $NET >/dev/null
docker run -d --name $P-pg --network $NET -e POSTGRES_PASSWORD=pgpw -e POSTGRES_USER=app postgres:16-alpine >/dev/null
docker run -d --name $P-mdb --network $NET -e MARIADB_ROOT_PASSWORD=mdbpw mariadb:11 --log-bin=binlog --server-id=1 >/dev/null
docker run -d --name $P-mail --network $NET axllent/mailpit:latest >/dev/null
docker run -d --name $P-s3 --network $NET --entrypoint sh chrislusf/seaweedfs:latest -c   'echo "{\"identities\":[{\"name\":\"admin\",\"credentials\":[{\"accessKey\":\"s3admin\",\"secretKey\":\"s3-pass-123\"}],\"actions\":[\"Admin\",\"Read\",\"Write\",\"List\"]}]}" > /tmp/s3.json && exec weed server -dir=/data -s3 -s3.config=/tmp/s3.json' >/dev/null
# aws-cli against the S3 test server
s3cli() { MSYS_NO_PATHCONV=1 docker run --rm --network $NET -e AWS_ACCESS_KEY_ID=s3admin -e AWS_SECRET_ACCESS_KEY=s3-pass-123 -e AWS_DEFAULT_REGION=us-east-1   --entrypoint sh amazon/aws-cli:latest -c "$1"; }
# Retention lock off: the test prunes restore points made seconds ago.
docker run -d --name $P-server --network $NET -e RBACKUP_ADMIN_PASSWORD=admin-pass-123 -e RBACKUP_LISTEN=0.0.0.0:8470 -e RBACKUP_RETENTION_LOCK_DAYS=0 "$IMAGE" >/dev/null
# Privileged: the btrfs snapshot stage mounts a loop device (the docker socket gives root anyway).
# Install the fixture tools in one foreground transaction before using them.
# the log spool at the same path as on the Docker host: the point-in-time streamers bind-mount it
docker run -d --name $P-agent --network $NET --user 0 --privileged -v /var/run/docker.sock:/var/run/docker.sock -v /var/lib/rbackup/pitr:/var/lib/rbackup/pitr \
  --entrypoint sleep "$IMAGE" infinity >/dev/null
docker exec $P-agent apk add -q docker-cli sqlite attr acl btrfs-progs >/dev/null

echo "waiting for databases"
for i in $(seq 60); do
  docker exec $P-pg pg_isready -U app >/dev/null 2>&1 && docker exec $P-mdb mariadb -uroot -pmdbpw -e 'select 1' >/dev/null 2>&1 && break
  sleep 2
done
docker exec $P-pg psql -U app -d app -c "CREATE TABLE t(x int); INSERT INTO t VALUES (1),(2),(3);" >/dev/null
docker exec $P-mdb mariadb -uroot -pmdbpw -e "CREATE DATABASE shop; CREATE TABLE shop.items(id int); INSERT INTO shop.items VALUES (7),(8);"

# Test data inside the agent: files, a symlink, a live SQLite DB in WAL mode.
docker exec $P-agent sh -c '
  mkdir -p /testdata/sub /testdata/empty
  head -c 5000000 /dev/urandom > /testdata/big.bin
  echo hello > /testdata/sub/hello.txt
  echo junk > /testdata/sub/junk.tmp   # default ignore pattern *.tmp
  ln -s sub/hello.txt /testdata/link
  sqlite3 /testdata/app.db "PRAGMA journal_mode=WAL; CREATE TABLE k(v); INSERT INTO k VALUES (42);" >/dev/null
  mkdir -p /restore && setfacl -d -m u:nobody:rwx /restore 2>/dev/null || echo "no ACL support on this filesystem"
  setfattr -n user.rbackup -v hello /testdata/sub/hello.txt 2>/dev/null || echo "no user xattrs on this filesystem"
  head -c 200000 /dev/urandom > /testdata/heal.bin   # one incompressible chunk, a loose chunk file
  truncate -s 64M /testdata/sparse.img && echo middle | dd of=/testdata/sparse.img bs=1M seek=20 conv=notrunc 2>/dev/null
  echo ready'

TOKEN=$(docker exec $P-server rbackup host-add testhost)
docker exec $P-agent rbackup enroll http://$P-server:8470 "$TOKEN"
# Restart loop like systemd (Restart=always): self-update and rollback rely on it.
# Only this run's containers count as databases (other projects may share the Docker host).
docker exec -d -e RBACKUP_CONTAINER_PREFIX=$P- $P-agent sh -c 'while true; do RBACKUP_CHECKPOINT_SECS=2 rbackup agent >>/var/log/agent.log 2>&1; sleep 1; done'

docker run --rm -i --network $NET -e S=http://$P-server:8470 -e P=$P alpine:3.22 sh -s <<'CHECK'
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
api GET /api/jobs/$J1 | jq -e '(.result | fromjson | .stats.files > 0 and .stats.new_files > 0) and .bytes_read > 0' >/dev/null || fail "file counts / bytes read missing"
JNEW=$(api GET /api/jobs/$J1 | jq .bytes_new)
SNEW=$(api GET /api/hosts/testhost/snapshots | jq --arg s "$SNAP" '.[] | select(.id == $s) | .bytes_new')
[ "$JNEW" -gt 0 ] && [ "$SNEW" = "$JNEW" ] || fail "restore point new bytes $SNEW, job uploaded $JNEW"
INFO=$(api GET /api/snapshots/testhost/$SNAP)
[ "$(echo "$INFO" | jq '.containers | length')" -ge 2 ] || fail "docker containers not recorded"
echo "$INFO" | jq -e --arg p "/_db/$P-pg/postgres/app.dump" '.dbs | map(.path) | index($p)' >/dev/null || { echo "$INFO" | jq .dbs; fail "per-database dump missing"; }
PGC="$P-pg"
api GET "/api/snapshots/testhost/$SNAP/ls?path=/_db/$PGC" | jq -e '.items | map(.path) | index("/_db/'"$PGC"'/postgres")' >/dev/null || fail "dump folder not listed"
echo "$INFO" | jq -e '[.containers[] | tostring] | all(test("PASSWORD") | not)' >/dev/null || fail "container env leaked into the manifest"
[ "$(echo "$INFO" | jq '.dbs | length')" -ge 2 ] || fail "expected >=2 db dumps"
api GET "/api/snapshots/testhost/$SNAP/ls?path=/testdata" | jq -e '.items | map(.path) | index("/testdata/app.db")' >/dev/null || fail "app.db missing"
api GET "/api/snapshots/testhost/$SNAP/ls?path=/testdata/sub" | jq -e '.items | map(.path) | index("/testdata/sub/junk.tmp") == null' >/dev/null || fail "*.tmp not ignored"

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
echo "== resumable single-file download (HTTP range)"
U="$S/api/snapshots/testhost/$LAST/download?path=/testdata/big.bin"
curl -fsS -b $J "$U" -o /tmp/full
code=$(curl -sS -b $J -r 1048500-1048699 -o /tmp/part -w '%{http_code}' "$U")
[ "$code" = 206 ] && [ "$(stat -c %s /tmp/part)" = 200 ] || fail "range request ($code)"
dd if=/tmp/full bs=1 skip=1048500 count=200 2>/dev/null | cmp -s - /tmp/part || fail "range content"
head -c 3000000 /tmp/full > /tmp/resumed && curl -fsS -b $J -C - -o /tmp/resumed "$U" && cmp -s /tmp/full /tmp/resumed || fail "resumed download differs"
api GET /api/health | jq -e '.packs.chunks > 0' >/dev/null || fail "small chunks not packed"

echo "== diff"
api GET "/api/snapshots/testhost/$LAST/diff?other=$(api GET /api/hosts/testhost/snapshots | jq -r '.[1].id')" | jq -e '.counts' >/dev/null || fail diff

echo "== dry-run restore writes nothing"
R=$(api POST /api/restore -d "{\"host\":\"testhost\",\"snapshot\":\"$LAST\",\"paths\":[\"/testdata\"],\"target_host\":\"testhost\",\"target_path\":\"/restore-dry\",\"overwrite\":\"skip\",\"dry_run\":true}" | jq .job)
[ "$(wait_job $R)" = success ] || fail "dry run"
api GET /api/jobs/$R | jq -e '.result | fromjson | .dry_run and .new > 3' >/dev/null || { api GET /api/jobs/$R | jq -r .result; fail "dry run result"; }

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
  cd /testdata && find . -type f ! -name "app.db*" ! -name junk.tmp -exec sha256sum {} + | sort > /tmp/a
  cd /restore/testdata && find . -type f ! -name "app.db*" ! -name junk.tmp -exec sha256sum {} + | sort > /tmp/b
  diff /tmp/a /tmp/b
  [ "$(readlink /restore/testdata/link)" = sub/hello.txt ]
  [ "$(sqlite3 /restore/testdata/app.db "select v from k")" = 42 ]
  [ ! -e /restore/testdata/app.db-wal ]
  [ ! -e /restore-dry ]
  # sparse file restored with holes, extended attribute restored
  [ "$(du -k /restore/testdata/sparse.img | cut -f1)" -lt 16384 ]
  if getfattr -n user.rbackup /testdata/sub/hello.txt >/dev/null 2>&1; then
    [ "$(getfattr --only-values -n user.rbackup /restore/testdata/sub/hello.txt)" = hello ]
  fi
  # an inherited default ACL of the target is not added to restored files
  if getfacl -d /restore 2>/dev/null | grep -q nobody; then
    ! getfacl /restore/testdata/sub/hello.txt 2>/dev/null | grep -q "user:nobody"
  fi
  # the agent keeps the last committed manifest
  test -s /var/lib/rbackup/parent.json.zst'
echo "restore content identical (sparse file with holes, xattrs)"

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

# One table from the per-database dump (pg_dump -Fc), the rest of the database untouched.
docker exec $P-pg psql -U app -d app -c "DROP TABLE t; CREATE TABLE keep_me(x int);" >/dev/null
docker run --rm -i --network $NET -e S=http://$P-server:8470 -e P=$P alpine:3.22 sh -s <<'CHECK'
set -eu
apk add -q curl jq >/dev/null
J=/tmp/jar
api() { m=$1; u=$2; shift 2; curl -fsS -b $J -c $J -X "$m" -H 'x-rbackup: 1' -H 'Content-Type: application/json' "$S$u" "$@"; }
api POST /api/login -d '{"user":"admin","pass":"admin-pass-123"}' >/dev/null
LAST=$(api GET /api/hosts/testhost/snapshots | jq -r '.[0].id')
DUMP="/_db/$P-pg/postgres/app.dump"
CT=$(echo "$DUMP" | cut -d/ -f3)
D=$(api POST /api/dbrestore -d "{\"host\":\"testhost\",\"snapshot\":\"$LAST\",\"path\":\"$DUMP\",\"target_host\":\"testhost\",\"container\":\"$CT\",\"database\":\"app\",\"table\":\"public.t\",\"confirm\":\"testhost/$CT/app\"}" | jq .job)
for i in $(seq 120); do st=$(api GET /api/jobs/$D | jq -r .status); case $st in queued|running) sleep 2;; *) break;; esac; done
[ "$st" = success ] || { api GET /api/jobs/$D | jq -r '.error, .log'; echo "FAIL table restore $st"; exit 1; }
CHECK
[ "$(docker exec $P-pg psql -U app -d app -tAc 'select count(*) from t')" = 3 ] || { echo "FAIL: table not restored from the per-database dump"; exit 1; }
docker exec $P-pg psql -U app -d app -tAc "select 1 from keep_me" >/dev/null || { echo "FAIL: table restore touched other tables"; exit 1; }
echo "single table restored from the per-database dump"

docker run -d --name $P-cli --network $NET -e S=http://$P-server:8470 alpine:3.22 sleep infinity >/dev/null
docker exec $P-cli sh -c 'apk add -q curl jq >/dev/null && cat > /usr/local/bin/api <<EOF
#!/bin/sh
m=\$1; u=\$2; shift 2
exec curl -fsS -b /tmp/j -c /tmp/j -X "\$m" -H "x-rbackup: 1" -H "Content-Type: application/json" "\$S\$u" "\$@"
EOF
chmod 755 /usr/local/bin/api && api POST /api/login -d "{\"user\":\"admin\",\"pass\":\"admin-pass-123\"}" >/dev/null'
capi() { docker exec $P-cli api "$@"; }
job_field() { (capi GET /api/jobs/$1 2>/dev/null || echo '{}') | docker exec -i $P-cli jq -r "$2 // empty"; }
wait_done() { for i in $(seq 300); do s=$(job_field $1 .status); case $s in queued|running|"") sleep 1;; *) echo $s; return;; esac; done; echo timeout; }

echo "== point-in-time recovery (PostgreSQL WAL, MariaDB binlog)"
CFG='"schedule":"","tz":"","includes":["/testdata"],"excludes":[],"stop_services":[],"retention":14,"full_day":0,"paused":false'
capi PUT /api/hosts/testhost -d '{'"$CFG"',"pitr":["'$P'-pg","'$P'-mdb"],"pitr_interval":5}' >/dev/null
B=$(capi POST /api/hosts/testhost/run -d '{"full":false}' | docker exec -i $P-cli jq .job)
[ "$(wait_done $B)" = success ] || { job_field $B '.error, .log' | tail -20; echo "FAIL: backup with point-in-time recovery"; exit 1; }
job_field $B .log | grep -q "base backup for point-in-time recovery" || { job_field $B .log | tail -20; echo "FAIL: no base backup"; exit 1; }
docker exec $P-pg psql -U app -d app -qc "CREATE TABLE pit(x int); INSERT INTO pit VALUES (1);"
docker exec $P-mdb mariadb -uroot -pmdbpw -e "CREATE TABLE shop.pit(x int); INSERT INTO shop.pit VALUES (1);"
sleep 2; T=$(date +%s); sleep 2
# after the target time: more data, then the accident
docker exec $P-pg psql -U app -d app -qc "INSERT INTO pit VALUES (2); DROP TABLE pit;"
docker exec $P-mdb mariadb -uroot -pmdbpw -e "INSERT INTO shop.pit VALUES (2); DROP DATABASE shop;"
sleep 1
# enabling PITR queues a scheduled upload at once: wait until it is done (409 meanwhile)
U=""
for i in $(seq 90); do r=$(capi POST /api/hosts/testhost/pitr/upload 2>/dev/null) && U=$(echo "$r" | docker exec -i $P-cli jq .job) && break; sleep 2; done
[ -n "$U" ] || { echo "FAIL: log upload could not be queued"; exit 1; }
[ "$(wait_done $U)" = success ] || { job_field $U '.error, .log' | tail -20; echo "FAIL: log upload"; exit 1; }
capi GET /api/hosts/testhost/pitr | docker exec -i $P-cli jq -e 'length == 2' >/dev/null || { echo "FAIL: log ranges"; exit 1; }
# PostgreSQL: a data directory that recovers until T, started in a fresh container
R=$(capi POST /api/pitr-restore -d '{"host":"testhost","container":"'$P'-pg","time":'$T',"target_host":"testhost","target":"/pitr-pg"}' | docker exec -i $P-cli jq .job)
[ "$(wait_done $R)" = success ] || { job_field $R '.error, .log' | tail -20; echo "FAIL: PostgreSQL point-in-time restore"; exit 1; }
docker create --name $P-pgr -e PGDATA=/var/lib/postgresql/pitr-pg postgres:16-alpine >/dev/null
docker cp -a $P-agent:/pitr-pg - | docker cp -a - $P-pgr:/var/lib/postgresql/
docker start $P-pgr >/dev/null
for i in $(seq 60); do [ "$(docker exec $P-pgr psql -U app -d app -tAc 'select pg_is_in_recovery()' 2>/dev/null)" = f ] && break; sleep 1; done
[ "$(docker exec $P-pgr psql -U app -d app -tAc 'select count(*) from pit' 2>&1)" = 1 ] || { job_field $R .log | tail -10; docker logs --tail 20 $P-pgr; echo "FAIL: PostgreSQL not recovered to the target time"; exit 1; }
docker rm -f $P-pgr >/dev/null  # a database the agent would try to dump
# MariaDB: the dump loaded, the binlogs replayed until T (before the DROP DATABASE)
R=$(capi POST /api/pitr-restore -d '{"host":"testhost","container":"'$P'-mdb","time":'$T',"target_host":"testhost","target":"'$P'-mdb","confirm":"testhost/'$P'-mdb"}' | docker exec -i $P-cli jq .job)
[ "$(wait_done $R)" = success ] || { job_field $R '.error, .log' | tail -20; echo "FAIL: MariaDB point-in-time restore"; exit 1; }
[ "$(docker exec $P-mdb mariadb -uroot -pmdbpw -N -e 'select count(*) from shop.pit')" = 1 ] || { echo "FAIL: MariaDB not replayed to the target time"; exit 1; }
[ "$(docker exec $P-mdb mariadb -uroot -pmdbpw -N -e 'select count(*) from shop.items')" = 2 ] || { echo "FAIL: MariaDB dump not loaded"; exit 1; }
# switched off: the next backup removes the streamers
capi PUT /api/hosts/testhost -d '{'"$CFG"',"pitr":[]}' >/dev/null
B=$(capi POST /api/hosts/testhost/run -d '{"full":false}' | docker exec -i $P-cli jq .job)
[ "$(wait_done $B)" = success ] || { job_field $B '.error, .log' | tail -10; echo "FAIL: backup after point-in-time recovery was switched off"; exit 1; }
! docker ps -a --format '{{.Names}}' | grep -q "rbackup-pitr-$P-" || { echo "FAIL: log streamers left running"; exit 1; }
docker rm -f $P-pgr >/dev/null
echo "point-in-time recovery ok (PostgreSQL and MariaDB to the second before the accident)"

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
# An agent reads chunks only for its own running restore job, and asks about them only in a job.
Z=0000000000000000000000000000000000000000000000000000000000000000
code=$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $OLDKEY" "$S/api/agent/chunk/$Z")
[ "$code" = 403 ] || { echo "FAIL: chunk served without a restore job ($code)"; exit 1; }
code=$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $OLDKEY" -H 'Content-Type: application/json' -d "[\"$Z\"]" "$S/api/agent/missing")
[ "$code" = 403 ] || { echo "FAIL: chunk lookup without a job ($code)"; exit 1; }
curl -fsSI "$S/" | grep -qi '^x-frame-options: deny' || { echo "FAIL: security headers missing"; exit 1; }
code=$(curl -s -o /dev/null -w '%{http_code}' -X POST "$S/api/logout")
[ "$code" = 403 ] || { echo "FAIL: logout without x-rbackup header ($code)"; exit 1; }
echo "agent scoping and headers ok"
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

# Chaos: server restart, network loss and a killed agent during backups.
wait_read() { # wait until job $1 has read more than $2 MiB
  for i in $(seq 300); do
    [ "$(job_field $1 .status)" = running ] && [ "$(job_field $1 .bytes_read)" -gt $(( $2 << 20 )) ] 2>/dev/null && return 0
    sleep 0.5
  done; echo "FAIL: job $1 never got going"; exit 1; }
chaos_files() { docker exec $P-agent sh -c "mkdir -p /testdata/$1 && for i in \$(seq 300); do head -c 1048576 /dev/urandom > /testdata/$1/f\$i; done"; }
# 160 Mbit/s keeps each run long enough to interfere with
capi PUT /api/hosts/testhost -d '{"schedule":"","tz":"","includes":["/testdata"],"excludes":[],"stop_services":[],"retention":14,"full_day":0,"paused":false,"bwlimit_kbit":160000}' >/dev/null

chaos_files c1
B=$(capi POST /api/hosts/testhost/run -d '{"full":false}' | docker exec -i $P-cli jq .job)
wait_read $B 40
docker restart -t 2 $P-server >/dev/null
[ "$(wait_done $B)" = success ] || { job_field $B '.error, .log' | tail -20; echo "FAIL: backup across a server restart"; exit 1; }
job_field $B .log | grep -q "upload limit 160000 kbit/s" || { echo "FAIL: bandwidth limit not applied"; exit 1; }
echo "backup survived a server restart"

chaos_files c2
B=$(capi POST /api/hosts/testhost/run -d '{"full":false}' | docker exec -i $P-cli jq .job)
wait_read $B 40
docker network disconnect $NET $P-agent
sleep 15
docker network connect $NET $P-agent
[ "$(wait_done $B)" = success ] || { job_field $B '.error, .log' | tail -20; echo "FAIL: backup across a network loss"; exit 1; }
echo "backup survived 15 s without network"

chaos_files c3
B=$(capi POST /api/hosts/testhost/run -d '{"full":false}' | docker exec -i $P-cli jq .job)
wait_read $B 80
# kill only once a checkpoint exists (progress is now reported before the first one)
for i in $(seq 120); do docker exec $P-agent test -s /var/lib/rbackup/checkpoint.json.zst && break; sleep 0.5; done
docker exec $P-agent pkill -x rbackup
[ "$(wait_done $B)" = failed ] || { echo "FAIL: killed agent's job not failed"; exit 1; }
job_field $B .error | grep -q "agent restarted" || { job_field $B .error; echo "FAIL: wrong error for a killed agent"; exit 1; }
B=$(capi POST /api/hosts/testhost/run -d '{"full":false}' | docker exec -i $P-cli jq .job)
[ "$(wait_done $B)" = success ] || { job_field $B '.error, .log' | tail -20; echo "FAIL: backup after agent kill"; exit 1; }
job_field $B .log | grep -q "resuming: [1-9]" || { job_field $B .log | head -5; echo "FAIL: interrupted run not resumed"; exit 1; }
# a restore interrupted by an agent restart continues on its own and skips finished files
SN=$(capi GET /api/hosts/testhost/snapshots | docker exec -i $P-cli jq -r '.[0].id')
R=$(capi POST /api/restore -d "{\"host\":\"testhost\",\"snapshot\":\"$SN\",\"paths\":[\"/testdata/c1\"],\"target_host\":\"testhost\",\"target_path\":\"/restore-c1\",\"overwrite\":\"skip\"}" | docker exec -i $P-cli jq .job)
wait_read $R 100
docker exec $P-agent pkill -x rbackup
[ "$(wait_done $R)" = failed ] || { echo "FAIL: interrupted restore not failed"; exit 1; }
for i in $(seq 20); do R2=$(job_field $R .log | grep -o 'resumed as job [0-9]*' | awk '{print $4}'); [ -n "$R2" ] && break; sleep 1; done
[ -n "$R2" ] || { job_field $R .log | tail -5; echo "FAIL: interrupted restore not resumed"; exit 1; }
[ "$(wait_done $R2)" = success ] || { job_field $R2 '.error, .log' | tail -20; echo "FAIL: resumed restore"; exit 1; }
job_field $R2 .log | grep -q "already restored by the interrupted run" || { job_field $R2 .log | tail -3; echo "FAIL: resumed restore started over"; exit 1; }
[ "$(docker exec $P-agent sh -c 'ls /restore-c1/testdata/c1 | wc -l')" = 300 ] || { echo "FAIL: resumed restore incomplete"; exit 1; }
docker exec $P-agent sh -c 'cd /testdata/c1 && sha256sum f* | sort > /tmp/a; cd /restore-c1/testdata/c1 && sha256sum f* | sort > /tmp/b; cmp -s /tmp/a /tmp/b && ! ls -A /restore-c1/testdata/c1 | grep -q rbackup-tmp' || { echo "FAIL: resumed restore differs"; exit 1; }
docker exec $P-agent rm -rf /restore-c1
echo "restore resumed after an agent restart"
docker exec $P-agent rm -rf /testdata/c1 /testdata/c2 /testdata/c3
capi PUT /api/hosts/testhost -d '{"schedule":"","tz":"","includes":["/testdata"],"excludes":[],"stop_services":[],"retention":14,"full_day":0,"paused":false,"bwlimit_kbit":0}' >/dev/null
echo "killed agent: job failed at once, next run resumed from the checkpoint"

# Filesystem snapshots: a btrfs filesystem is read from a snapshot that is removed afterwards.
if docker exec $P-agent sh -c 'truncate -s 300M /btr.img && mkfs.btrfs -q /btr.img && mkdir -p /btr && mount -o loop /btr.img /btr && mkdir -p /btr/data && head -c 300000 /dev/urandom > /btr/data/blob && echo snap > /btr/data/note.txt'; then
capi PUT /api/hosts/testhost -d '{"schedule":"","tz":"","includes":["/testdata","/btr"],"excludes":[],"stop_services":[],"retention":14,"full_day":0,"paused":false,"fs_snapshot":true}' >/dev/null
B=$(capi POST /api/hosts/testhost/run -d '{"full":false}' | docker exec -i $P-cli jq .job)
[ "$(wait_done $B)" = success ] || { job_field $B '.error, .log' | tail -20; echo "FAIL: backup with btrfs snapshot"; exit 1; }
job_field $B .log | grep -q "btrfs snapshot of /btr" || { job_field $B .log | tail -20; echo "FAIL: /btr not read from a snapshot"; exit 1; }
docker exec $P-agent sh -c '! ls -d /btr/.rbackup-snap-* 2>/dev/null' || { echo "FAIL: btrfs snapshot left behind"; exit 1; }
SN=$(capi GET /api/hosts/testhost/snapshots | docker exec -i $P-cli jq -r '.[0].id')
capi GET "/api/snapshots/testhost/$SN/ls?path=/btr/data" | docker exec -i $P-cli jq -e '.items | map(.path) | index("/btr/data/note.txt")' >/dev/null || { echo "FAIL: snapshot content not under its live path"; exit 1; }
capi PUT /api/hosts/testhost -d '{"schedule":"","tz":"","includes":["/testdata"],"excludes":[],"stop_services":[],"retention":14,"full_day":0,"paused":false,"fs_snapshot":false}' >/dev/null
docker exec $P-agent sh -c 'umount /btr && rm -f /btr.img'
echo "btrfs filesystem backed up from a snapshot, snapshot removed"
else
  docker exec $P-agent rm -f /btr.img
  echo "btrfs not available on this Docker host (no kernel support): snapshot stage skipped"
fi

# Self-heal: a damaged chunk is removed by verification and uploaded again by the next backup.
# the chunk id is keyed (repository format 2): derived from the repository key as in repo.rs
K=$(docker exec -u 0 $P-server cat /data/keys/repo.key | tr -d '
')
H=$(docker exec -e K="$K" $P-agent sh -c 'apk add -q b3sum >/dev/null && printf %s "$K" | xxd -r -p | b3sum --derive-key "rbackup 2026-12 chunk id" --no-names | xxd -r -p | b3sum --keyed --no-names /testdata/heal.bin')
docker exec -u 0 $P-server sh -c "f=/data/repo/chunks/\$(echo $H | cut -c1-2)/$H; test -f \$f && printf X | dd of=\$f bs=1 seek=100 conv=notrunc 2>/dev/null" || { echo "FAIL: test setup, chunk of heal.bin not found"; exit 1; }
wait_maint() {
  sleep 3
  for i in $(seq 120); do s=$(capi GET /api/health | docker exec -i $P-cli jq -r '.maintenance[0].status'); [ "$s" = running ] || break; sleep 2; done
  echo "$s"
}
capi POST /api/health/verify -d '{"full":true}' >/dev/null
[ "$(wait_maint)" = failed ] || { echo "FAIL: damaged chunk not detected"; exit 1; }
[ "$(capi GET /api/health | docker exec -i $P-cli jq .bad_chunks)" -ge 1 ] || { echo "FAIL: damaged chunk not recorded"; exit 1; }
B=$(capi POST /api/hosts/testhost/run -d '{"full":false}' | docker exec -i $P-cli jq .job)
[ "$(wait_done $B)" = success ] || { job_field $B '.error, .log' | tail -20; echo "FAIL: backup after damage"; exit 1; }
job_field $B .log | grep -q "healed" || { echo "FAIL: chunk not uploaded again"; exit 1; }
[ "$(capi GET /api/health | docker exec -i $P-cli jq .bad_chunks)" = 0 ] || { echo "FAIL: bad chunk still pending"; exit 1; }
capi POST /api/health/verify -d '{"full":true}' >/dev/null
[ "$(wait_maint)" = success ] || { capi GET /api/health | docker exec -i $P-cli jq '.maintenance[0]'; echo "FAIL: verification after healing"; exit 1; }
echo "damaged chunk removed, re-uploaded and verified"

# Disaster recovery: restore straight from the repo with only the key.
docker exec $P-server sh -c '
  set -e
  rbackup dr-list /data/repo /data/keys/repo.key testhost | tail -1
  id=$(rbackup dr-list /data/repo /data/keys/repo.key testhost | tail -1 | cut -f2)
  rbackup dr-restore /data/repo /data/keys/repo.key testhost "$id" /testdata/sub /tmp/dr
  grep -q hello /tmp/dr/testdata/sub/hello.txt'
echo "DR restore ok"

echo "== copy backups (directory + S3 on SeaweedFS)"
docker exec $P-server mkdir -p /data/copy
s3cli "for i in \$(seq 60); do aws --endpoint-url http://$P-s3:8333 s3 mb s3://rbk >/dev/null 2>&1 && exit 0; sleep 1; done; exit 1" || { echo "FAIL: S3 test server"; exit 1; }
capi POST /api/copies -d '{"name":"usb","config":{"kind":"path","path":"/data/copy"}}' >/dev/null
S3CFG='{"kind":"s3","s3":{"endpoint":"http://'$P'-s3:8333","region":"us-east-1","bucket":"rbk","prefix":"site1/","access_key":"s3admin","secret_key":"s3-pass-123","path_style":true}}'
capi POST /api/copy-test -d '{"name":"s3","config":'"$S3CFG"'}' >/dev/null || { echo "FAIL: S3 connection test"; exit 1; }
capi POST /api/copies -d '{"name":"s3","config":'"$S3CFG"'}' >/dev/null
for t in usb s3; do
  J=$(capi POST /api/copies/$t/run | docker exec -i $P-cli jq .job)
  [ "$(wait_done $J)" = success ] || { job_field $J '.error, .log' | tail -20; echo "FAIL: copy to $t"; exit 1; }
done
# the secret key is never sent back
capi GET /api/copies | docker exec -i $P-cli jq -e 'map(select(.name=="s3"))[0].config.s3.secret_key == "********"' >/dev/null || { echo "FAIL: secret key exposed"; exit 1; }
N=$(docker exec $P-server sh -c 'ls /data/repo/snapshots/testhost | wc -l')
docker exec $P-server sh -c 'rbackup dr-list /data/copy /data/keys/repo.key testhost | tail -1' | grep -q . || { echo "FAIL: directory copy not readable"; exit 1; }
M=$(s3cli "aws --endpoint-url http://$P-s3:8333 s3 ls --recursive s3://rbk/site1/snapshots/testhost/ | wc -l")
[ "$M" = "$N" ] || { echo "FAIL: S3 copy has $M restore points, repository $N"; exit 1; }
# a second run sends nothing new
J=$(capi POST /api/copies/s3/run | docker exec -i $P-cli jq .job)
[ "$(wait_done $J)" = success ] && job_field $J .log | grep -q "done: 0 files" || { job_field $J .log | tail -5; echo "FAIL: unchanged repository copied again"; exit 1; }
echo "copy backups ok ($N restore points in both copies)"

echo "== export a restore point to S3 (multipart: > 64 MiB)"
for id in $(capi GET /api/hosts/testhost/snapshots | docker exec -i $P-cli jq -r '.[].id'); do
  capi GET "/api/snapshots/testhost/$id/ls?path=/testdata/c1" | docker exec -i $P-cli jq -e '.items | length > 0' >/dev/null && break
done
J=$(capi POST /api/snapshots/testhost/$id/export -d '{"target":"s3","path":"/testdata/c1"}' | docker exec -i $P-cli jq .job)
[ "$(wait_done $J)" = success ] || { job_field $J '.error, .log' | tail -20; echo "FAIL: export"; exit 1; }
X=$(s3cli "aws --endpoint-url http://$P-s3:8333 s3 ls s3://rbk/site1/exports/testhost-$id-c1.tar.zst" | awk '{print $3}')
[ "${X:-0}" -gt $((64 << 20)) ] || { echo "FAIL: export is ${X:-missing} bytes"; exit 1; }
echo "export ok ($((X >> 20)) MiB in S3)"

# Browser tests of the web UI (wizards, grid, roles) against this environment.
here=$(cd "$(dirname "$0")/.." && (pwd -W 2>/dev/null || pwd))
MSYS_NO_PATHCONV=1 docker run --rm --network $NET --ipc=host -v "$here/tests/ui:/src:ro" -e BASE_URL=http://$P-server:8470 \
  mcr.microsoft.com/playwright:v1.66.1-noble@sha256:6e51ecafc37cbc4a35e851b5610767561f89e7f0de7d2e91032b74a24f854199 sh -c 'cp -r /src /ui && cd /ui && npm ci --silent --no-audit --no-fund && npx playwright test'
echo "UI tests passed"
echo "ALL INTEGRATION TESTS PASSED"
