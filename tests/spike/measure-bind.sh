#!/bin/sh
# Measure which entrypoints honour HOSTNAME. Usage: sh tests/spike/measure-bind.sh
# Never touches ~/.9router: DATA_DIR is a throwaway copy of tests/spike/data.
set -u
REPO=$(cd "$(dirname "$0")/../.." && pwd)
OUT=$(mktemp -d /tmp/9r-bind.XXXXXX)
PORT_BASE=${PORT_BASE:-20240}

run_case() {
  label="$1"; dir="$2"; hostmode="$3"; port="$4"; shift 4
  data="$OUT/data-$port"
  cp -r "$REPO/tests/spike/data" "$data"
  ( cd "$dir" && env -u HOSTNAME DATA_DIR="$data" PORT="$port" \
      INITIAL_PASSWORD=spike-test-pw \
      JWT_SECRET=spike-jwt-secret-0123456789abcdef \
      API_KEY_SECRET=spike-api-key-secret \
      DISABLE_BACKGROUND_TOKEN_REFRESH=1 NEXT_TELEMETRY_DISABLED=1 TZ=UTC \
      ${hostmode:+HOSTNAME=$hostmode} \
      "$@" >"$OUT/$label.log" 2>&1 & echo $! >"$OUT/$label.pid" )
  for _ in $(seq 1 60); do
    curl -sf -o /dev/null "http://127.0.0.1:$port/api/health" && break
    sleep 1
  done
  listen=$(ss -ltn 2>/dev/null | awk -v p=":$port" '$4 ~ p {print $4}' | head -1)
  lan=$(ip -4 addr show scope global 2>/dev/null | awk '/inet /{print $2}' | cut -d/ -f1 | head -1)
  lan_code="n/a"
  if [ -n "$lan" ]; then
    lan_code=$(curl -s -o /dev/null -m 3 -w '%{http_code}' "http://$lan:$port/api/health")
  fi
  reset_code=$(curl -s -o /dev/null -m 3 -w '%{http_code}' -X POST "http://127.0.0.1:$port/api/auth/reset-password")
  pid=$(cat "$OUT/$label.pid" 2>/dev/null)
  # custom-server spawns next as the listener; kill the whole process group of the port
  lpid=$(ss -ltnp 2>/dev/null | awk -v p=":$port" '$4 ~ p {print}' | grep -o 'pid=[0-9]*' | cut -d= -f2 | head -1)
  [ -n "${lpid:-}" ] && kill "$lpid" 2>/dev/null
  sleep 1
  echo "$label | hostname=${hostmode:-<unset>} | listen=${listen:-NONE} | lan_health=$lan_code | loopback_reset=$reset_code"
}

i=0
for hm in 127.0.0.1 "" 0.0.0.0; do
  i=$((i+1)); run_case "repo-custom-server-${hm:-unset}" "$REPO" "$hm" $((PORT_BASE+i)) node custom-server.js
done
i=10
for hm in 127.0.0.1 "" 0.0.0.0; do
  i=$((i+1)); run_case "standalone-custom-server-${hm:-unset}" "$REPO/.next/standalone" "$hm" $((PORT_BASE+i)) node custom-server.js
done
i=20
for hm in 127.0.0.1 "" 0.0.0.0; do
  i=$((i+1)); run_case "next-start-${hm:-unset}" "$REPO" "$hm" $((PORT_BASE+i)) node node_modules/next/dist/bin/next start -p $((PORT_BASE+i))
done
echo "logs: $OUT"
