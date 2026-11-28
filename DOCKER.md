# Docker

Run 5Router in a container: Rust backend + prebuilt React SPA in a single Alpine image. No published image exists yet — build it from this repository.

---

# 👤 For Users

## Quick start

```bash
docker build -t 5router .

docker run -d \
  -p 60606:60606 \
  -v "$HOME/.5router:/app/data" \
  -e DATA_DIR=/app/data \
  --name 5router \
  5router
```

App listens on port `60606`. Open: http://localhost:60606

> Port `60606` is 5Router's own port. The stock 9Router uses `20128`, so both can run side by side.

## Manage container

```bash
docker logs -f 5router        # view logs
docker stop 5router           # stop
docker start 5router          # start again
docker rm -f 5router          # remove
```

## Data persistence

```bash
-v "$HOME/.5router:/app/data" \
-e DATA_DIR=/app/data
```

Without `DATA_DIR`, the app falls back to `~/.5router` (macOS/Linux). In the container, `DATA_DIR=/app/data` makes the bind mount work.

Data layout under `$DATA_DIR/`:

```text
$DATA_DIR/
├── db/
│   ├── data.sqlite       # main SQLite database
│   └── backups/          # auto backups
└── ...                   # certs, logs, runtime configs
```

Host path: `$HOME/.5router/db/data.sqlite`
Container path: `/app/data/db/data.sqlite`

## Optional env vars

```bash
docker run -d \
  -p 60606:60606 \
  -v "$HOME/.5router:/app/data" \
  -e DATA_DIR=/app/data \
  -e PORT=60606 \
  -e HOSTNAME=0.0.0.0 \
  -e DEBUG=true \
  --name 5router \
  5router
```

`APP_VERSION` sets what `/api/version` reports; the image build passes the release version automatically.

## Optional Headroom sidecar

The 5Router image does not bundle Python or Headroom. To use Headroom in Docker, run it as a separate service and point 5Router at that proxy:

```yaml
services:
  5router:
    image: 5router
    ports:
      - "60606:60606"
    volumes:
      - "$HOME/.5router:/app/data"
    environment:
      DATA_DIR: /app/data
      HEADROOM_URL: http://headroom:8787
    depends_on:
      - headroom

  headroom:
    image: ghcr.io/chopratejas/headroom:latest
    ports:
      - "8787:8787"
```

In the dashboard, open `Endpoint` → `Token Saver` → `Headroom`, confirm the URL is `http://headroom:8787`, recheck status, then enable Headroom.

If Headroom runs on the Docker host instead of as a sidecar, use `http://host.docker.internal:8787` on macOS/Windows. On Linux, add `--add-host=host.docker.internal:host-gateway` or the equivalent compose `extra_hosts` entry.

## Compose

`docker-compose.yml` builds this repository and runs 5Router with the Headroom sidecar bound to loopback:

```bash
docker compose up -d --build
```

---

# 🛠 For Developers

## Build image locally

```bash
docker build -t 5router .

docker run --rm -p 60606:60606 \
  -v "$HOME/.5router:/app/data" \
  -e DATA_DIR=/app/data \
  5router
```

The Dockerfile uses the official Alpine, npm and crates.io registries by default. Regional mirrors can be supplied when needed:

```bash
docker build \
  --build-arg ALPINE_MIRROR=mirrors.aliyun.com \
  --build-arg NPM_REGISTRY=https://registry.npmmirror.com/ \
  -t 5router .
```

## Image layout

| Stage | Base | Produces |
|---|---|---|
| `web` | `node:22.23.4-alpine` | `web/dist` (Vite SPA build) |
| `builder` | `rust:1.100-alpine` | `/app/5router-server` (`cargo build --release -p server`) |
| runner | `alpine:3.20` | both artifacts + `package.json`, runs as `nobody` |

Runtime defaults: `PORT=60606`, `HOSTNAME=0.0.0.0`, `DATA_DIR=/app/data`, `SPA_DIR=/app/web/dist`, `HOME=/app/data`.

`nodejs` is installed in the runner only for the optional pxpipe helper (it shells out to `node`/`npm`). The HTTP server is the Rust binary; the dashboard is the Vite React SPA built in the `web` stage.

## Unverified in CI

There is no publish workflow for a 5Router image — no registry or package namespace exists yet. When one is added, the smoke test must probe `GET http://127.0.0.1:60606/api/health`, matching the internal port above.
