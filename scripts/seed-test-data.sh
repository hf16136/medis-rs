#!/usr/bin/env bash
# Fills a test server with the sample keys the GUI tests (and screenshots) expect.
#
#   ./scripts/seed-test-data.sh [port] [cli]
#
# port: default 6379. cli: redis-cli (default) or valkey-cli.
# Then run the tests with MEDIS_TEST_REDIS=redis://127.0.0.1:<port>.
set -euo pipefail
PORT="${1:-6379}"
CLI="${2:-redis-cli}"
r() { "$CLI" -p "$PORT" "$@" >/dev/null; }

r SET greeting "hello world"
r SET config:app '{"name":"medis","theme":"dark","tabs":["content","terminal"]}'
r SET token:b64 "eyJ1c2VyIjoiYWxpY2UiLCJyb2xlIjoiYWRtaW4ifQ=="
r HSET user:1 name alice email alice@example.com plan pro
r HSET user:2 name bob email bob@example.com plan free
r HSET user:3 name carol email carol@example.com plan pro
r SADD tags rust redis egui valkey
r RPUSH queue:jobs job1 job2 job3
r ZADD leaderboard 120 alice 95 bob 70 carol
r SET session:a1 active EX 86400
r SET session:b2 active EX 86400
for i in $(seq 1 30); do r SET "bulk:key:$i" "value $i"; done
"$CLI" -p "$PORT" DEL events >/dev/null
r XADD events '*' type signup user alice
r XADD events '*' type login user bob
r XADD events '*' type purchase user alice amount 42
# A gzip-compressed JSON value (for the Gzip view).
printf '{"compressed":true,"note":"stored gzip-compressed"}' | gzip -c | "$CLI" -p "$PORT" -x SET blob:gz >/dev/null
echo "Seeded $("$CLI" -p "$PORT" DBSIZE) keys on port $PORT"
