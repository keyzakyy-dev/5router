#!/bin/sh
# Spike runner. `app record --fresh tests/spike/data` copies the dataset into the
# temporary working directory the server starts in, so take DATA_DIR from there and
# never fall back to the user's real ~/.9router.
set -e
REPO=$(cd "$(dirname "$0")/../.." && pwd)
if [ -f "$PWD/db/data.sqlite" ]; then
  DATA="$PWD"
elif [ -f "$PWD/data/db/data.sqlite" ]; then
  DATA="$PWD/data"
elif [ -f "$PWD/tests/spike/data/db/data.sqlite" ]; then
  DATA="$PWD/tests/spike/data"
else
  echo "spike: no db/data.sqlite in $PWD — refusing to start against real DATA_DIR" >&2
  exit 64
fi
export DATA_DIR="$DATA"
export PORT="${PORT:-20129}"
export HOSTNAME=127.0.0.1
export INITIAL_PASSWORD=spike-test-pw
export JWT_SECRET=spike-jwt-secret-0123456789abcdef
export API_KEY_SECRET=spike-api-key-secret
export DISABLE_BACKGROUND_TOKEN_REFRESH=1
export NEXT_TELEMETRY_DISABLED=1
cd "$REPO"
exec node custom-server.js
