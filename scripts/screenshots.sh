#!/bin/sh
# Demo environment with three hosts, then screenshots of every web UI view into assets/screenshots/.
#   docker build -t rbackup:test . && sh scripts/screenshots.sh   # Git Bash on Windows: MSYS_NO_PATHCONV=1
# Uses only made-up hosts and data; nothing from the machine running it ends up in the images
# (agents see only containers whose name starts with this run's prefix).
set -eu
IMAGE=${IMAGE:-rbackup:test}
P=rbdemo
NET=$P-net
HOSTS="web-01 db-01 files-01"
cleanup() {
  docker rm -f $P-server $P-cli $P-pg $P-mdb $(for h in $HOSTS; do echo $P-$h; done) >/dev/null 2>&1 || true
  docker network rm $NET >/dev/null 2>&1 || true
}
[ "${KEEP:-}" = 1 ] || trap cleanup EXIT
cleanup

docker network create $NET >/dev/null
docker run -d --name $P-pg --network $NET -e POSTGRES_PASSWORD=pgpw -e POSTGRES_USER=shop postgres:16-alpine >/dev/null
docker run -d --name $P-mdb --network $NET -e MARIADB_ROOT_PASSWORD=mdbpw mariadb:11 >/dev/null
docker run -d --name $P-server --network $NET -e RBACKUP_ADMIN_PASSWORD=admin-pass-123 -e RBACKUP_LISTEN=0.0.0.0:8470 \
  -e RBACKUP_AGENT_URL=http://backup.example.internal:8470 "$IMAGE" >/dev/null
for h in $HOSTS; do
  sock=""; [ $h = db-01 ] && sock="-v /var/run/docker.sock:/var/run/docker.sock"
  docker run -d --name $P-$h --hostname $h --network $NET --user 0 $sock --entrypoint sleep "$IMAGE" infinity >/dev/null
done
docker exec $P-db-01 apk add -q docker-cli >/dev/null
for i in $(seq 60); do
  docker exec $P-pg pg_isready -U shop >/dev/null 2>&1 && docker exec $P-mdb mariadb -uroot -pmdbpw -e 'select 1' >/dev/null 2>&1 && break
  sleep 2
done
docker exec $P-pg psql -U shop -d shop -c "CREATE TABLE orders(id int, total numeric); INSERT INTO orders SELECT g, g*1.5 FROM generate_series(1,5000) g;" >/dev/null
docker exec $P-mdb mariadb -uroot -pmdbpw -e "CREATE DATABASE wiki; CREATE TABLE wiki.pages(id int, title text); INSERT INTO wiki.pages VALUES (1,'Home'),(2,'Runbook');"

# Made-up files per host.
docker exec $P-web-01 sh -c 'mkdir -p /srv/www/site/assets /etc/nginx/conf.d
  for p in index about contact blog; do echo "<h1>$p</h1>" > /srv/www/site/$p.html; done
  head -c 3000000 /dev/urandom > /srv/www/site/assets/hero.jpg
  printf "server {\n  listen 80;\n  root /srv/www/site;\n}\n" > /etc/nginx/conf.d/site.conf'
docker exec $P-db-01 sh -c 'mkdir -p /srv/app && printf "DATABASE_URL=postgres://shop@db/shop\n" > /srv/app/app.env'
docker exec $P-files-01 sh -c 'mkdir -p /srv/share/projects /srv/share/photos
  for i in $(seq 40); do head -c 400000 /dev/urandom > /srv/share/photos/img_$i.jpg; done
  for i in $(seq 20); do seq 1 $((i*500)) > /srv/share/projects/report-$i.txt; done
  printf "Quarterly notes\n- migrate storage\n- test restores\n" > /srv/share/projects/notes.md'

for h in $HOSTS; do
  TOKEN=$(docker exec $P-server rbackup host-add $h)
  docker exec $P-$h rbackup enroll http://$P-server:8470 "$TOKEN" >/dev/null
  docker exec -d -e RBACKUP_CONTAINER_PREFIX=$P- $P-$h sh -c 'while true; do rbackup agent >>/var/log/agent.log 2>&1; sleep 1; done'
done

# API calls from a helper container on the demo network.
docker run -d --name $P-cli --network $NET -e S=http://$P-server:8470 alpine:3.22 sleep infinity >/dev/null
docker exec $P-cli sh -c 'apk add -q curl jq >/dev/null
cat > /usr/local/bin/api <<"A"
#!/bin/sh
m=$1; u=$2; shift 2
exec curl -fsS -b /tmp/jar -c /tmp/jar -X "$m" -H "x-rbackup: 1" -H "Content-Type: application/json" "$S$u" "$@"
A
chmod +x /usr/local/bin/api
until curl -fsS $S/healthz >/dev/null 2>&1; do sleep 1; done
api POST /api/login -d "{\"user\":\"admin\",\"pass\":\"admin-pass-123\"}" >/dev/null'
api() { docker exec $P-cli api "$@"; }
wait_job() { for i in $(seq 300); do st=$(api GET /api/jobs/$1 | docker exec -i $P-cli jq -r .status); case $st in queued|running) sleep 2;; *) echo "$st"; return;; esac; done; echo timeout; }
backup() { id=$(api POST /api/hosts/$1/run -d "{\"full\":$2}" | docker exec -i $P-cli jq .job); echo "$1 backup $id: $(wait_job $id)"; }
cfg() { api PUT /api/hosts/$1 -d "{\"schedule\":\"\",\"tz\":\"\",\"includes\":$2,\"excludes\":[],\"stop_services\":[],\"retention\":14,\"full_day\":0,\"paused\":false}" >/dev/null; }
cfg web-01 '["/srv","/etc/nginx"]'; cfg db-01 '["/srv"]'; cfg files-01 '["/srv/share"]'

for h in $HOSTS; do backup $h true; done
# Day 2 and 3: files change between the backups, so restore points differ.
for round in 2 3; do
  docker exec $P-web-01 sh -c "echo '<h1>post $round</h1>' > /srv/www/site/post-$round.html; echo '<!-- v$round -->' >> /srv/www/site/index.html"
  docker exec $P-db-01 sh -c "echo 'LOG_LEVEL=info' >> /srv/app/app.env"
  docker exec $P-pg psql -U shop -d shop -c "INSERT INTO orders SELECT g, g*2 FROM generate_series(1,2000) g;" >/dev/null
  docker exec $P-files-01 sh -c "head -c 2000000 /dev/urandom > /srv/share/photos/new_$round.jpg; rm -f /srv/share/projects/report-$round.txt; echo '- round $round done' >> /srv/share/projects/notes.md"
  for h in $HOSTS; do backup $h false; done
done
SNAP=$(api GET /api/hosts/files-01/snapshots | docker exec -i $P-cli jq -r '.[0].id')
api PUT /api/snapshots/files-01/$SNAP/protect -d '{"protected":true}' >/dev/null
id=$(api POST /api/restore -d "{\"host\":\"files-01\",\"snapshot\":\"$SNAP\",\"paths\":[\"/srv/share/projects\"],\"target_host\":\"files-01\",\"target_path\":\"/restore\",\"overwrite\":\"skip\"}" | docker exec -i $P-cli jq .job)
echo "restore $id: $(wait_job $id)"
api POST /api/health/verify -d '{"full":true}' >/dev/null
sleep 20

# An offline agent gives the dashboard and alerts something to show.
docker stop $P-web-01 >/dev/null

here=$(cd "$(dirname "$0")/.." && (pwd -W 2>/dev/null || pwd))
mkdir -p "$here/assets/screenshots"
MSYS_NO_PATHCONV=1 docker run --rm --network $NET --ipc=host -v "$here/tests/ui:/src:ro" -v "$here/assets/screenshots:/out" \
  -e BASE_URL=http://$P-server:8470 -e OUT=/out \
  mcr.microsoft.com/playwright:v1.64.1-noble sh -c 'cp -r /src /ui && cd /ui && npm ci --silent --no-audit --no-fund && npx playwright test -c screenshots.config.js'
echo "screenshots in assets/screenshots"
