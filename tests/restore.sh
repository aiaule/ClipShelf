#!/bin/sh
set -eu

test "$#" -eq 2
dump=$1
test_account=$2
compose() { docker compose -f compose.yaml -f compose.publish.yaml "$@"; }
umask 077
mkdir -p "$(dirname "$dump")"
compose exec -T db pg_dump --no-owner -Fc -U clipshelf -d clipshelf > "$dump"
test -s "$dump"

restore=$(docker run -d --network none --tmpfs /var/lib/postgresql/data \
    -e POSTGRES_HOST_AUTH_METHOD=trust -e POSTGRES_USER=clipshelf -e POSTGRES_DB=clipshelf postgres:17-alpine)
trap 'docker rm -f "$restore" >/dev/null' EXIT
for attempt in $(seq 1 30); do
    if docker exec "$restore" pg_isready -h 127.0.0.1 -U clipshelf -d clipshelf >/dev/null; then break; fi
    sleep 1
done
docker exec -i "$restore" pg_restore -U clipshelf -d clipshelf --no-owner --exit-on-error < "$dump"

verify() {
    "$@" -U clipshelf -d clipshelf -At -v ON_ERROR_STOP=1 -v test_account="$test_account" <<'SQL'
SELECT a.id, a.last_sequence, count(i.id), count(i.body) FROM accounts a
LEFT JOIN items i ON i.account_id=a.id WHERE a.username=:'test_account' GROUP BY a.id;
SQL
}
active=$(verify compose exec -T db psql)
restored=$(verify docker exec -i "$restore" psql)
test -n "$active"
test "$active" = "$restored"
printf 'Isolated restore matched active data: %s\n' "$restored"
