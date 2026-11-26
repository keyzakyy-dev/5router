#!/bin/sh
# Spike harness: starts the local MITM, then the original app pointed at it via
# HTTPS_PROXY + NODE_EXTRA_CA_CERTS. `app record --fresh` copies the dataset into
# the case workdir, so DATA_DIR comes from $PWD — never the real ~/.9router.
set -e
REPO=$(cd "$(dirname "$0")/../../.." && pwd)
DIR="$REPO/tests/spike/provider-stub"

if [ -f "$PWD/tests/spike/provider-stub/data/db/data.sqlite" ]; then
  DATA="$PWD/tests/spike/provider-stub/data"
elif [ -f "$PWD/db/data.sqlite" ]; then
  DATA="$PWD"
elif [ -f "$PWD/data/db/data.sqlite" ]; then
  DATA="$PWD/data"
else
  echo "provider-stub: no db/data.sqlite in $PWD — refusing real DATA_DIR" >&2
  exit 64
fi

node "$DIR/mitm.mjs" 20998 "$DIR" &
MITM=$!
trap 'kill $MITM 2>/dev/null' EXIT INT TERM
# Wait for the proxy socket.
i=0; until [ $i -ge 40 ]; do
  if command -v nc >/dev/null 2>&1; then nc -z 127.0.0.1 20998 && break; else
    node -e 'require("net").connect(20998,"127.0.0.1").on("connect",()=>process.exit(0)).on("error",()=>process.exit(1))' 2>/dev/null && break
  fi
  i=$((i+1)); sleep 0.25
done

export DATA_DIR="$DATA"
export PORT="${PORT:-20129}"
export HOSTNAME=127.0.0.1
export INITIAL_PASSWORD=spike-test-pw
export JWT_SECRET=spike-jwt-secret-0123456789abcdef
export API_KEY_SECRET=spike-api-key-secret
export DISABLE_BACKGROUND_TOKEN_REFRESH=1
export NEXT_TELEMETRY_DISABLED=1
export TZ=UTC
export HTTPS_PROXY=http://127.0.0.1:20998
export HTTP_PROXY=http://127.0.0.1:20998
export NO_PROXY=127.0.0.1,localhost
export NODE_EXTRA_CA_CERTS="$DIR/ca.crt"
cd "$REPO"
exec node custom-server.js
