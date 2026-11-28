# syntax=docker/dockerfile:1.7
# 5Router runtime: Rust backend + prebuilt React SPA.
ARG RUST_IMAGE=rust:1.100-alpine
ARG NODE_IMAGE=node:22.23.4-alpine
ARG ALPINE_MIRROR=dl-cdn.alpinelinux.org
ARG NPM_REGISTRY=https://registry.npmjs.org/
# Mirrors `package.json` for local builds; CI overrides it with the release tag.
ARG APP_VERSION=0.1.0

FROM ${NODE_IMAGE} AS web
ARG ALPINE_MIRROR
ARG NPM_REGISTRY
WORKDIR /app/web

RUN if [ "$ALPINE_MIRROR" != "dl-cdn.alpinelinux.org" ]; then \
      sed -i "s|dl-cdn.alpinelinux.org|${ALPINE_MIRROR}|g" /etc/apk/repositories; \
    fi

COPY web/package.json web/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm \
    npm ci --registry="${NPM_REGISTRY}"

COPY web/ ./
# `web/src/shared/constants/config.js` reads `../../../package.json` (aliased to the
# repo root) for the product version printed in the dashboard.
COPY package.json /app/package.json
RUN npx vite build

FROM ${RUST_IMAGE} AS builder
ARG ALPINE_MIRROR
WORKDIR /app/rust

RUN if [ "$ALPINE_MIRROR" != "dl-cdn.alpinelinux.org" ]; then \
      sed -i "s|dl-cdn.alpinelinux.org|${ALPINE_MIRROR}|g" /etc/apk/repositories; \
    fi

RUN apk add --no-cache musl-dev
COPY rust/ ./
RUN --mount=type=cache,target=/app/rust/target \
    --mount=type=cache,target=/usr/local/cargo/registry \
    cargo build --release -p server \
 && cp target/release/server /usr/local/bin/5router-server

FROM alpine:3.20 AS runner
ARG ALPINE_MIRROR
ARG APP_VERSION
WORKDIR /app

RUN if [ "$ALPINE_MIRROR" != "dl-cdn.alpinelinux.org" ]; then \
      sed -i "s|dl-cdn.alpinelinux.org|${ALPINE_MIRROR}|g" /etc/apk/repositories; \
    fi

LABEL org.opencontainers.image.title="5router" \
      org.opencontainers.image.version="${APP_VERSION}"

# The rebrand's own port, so a container never claims 9Router's 20128 on the
# host. The CI publish workflow probes this same internal port.
ENV PORT=60606
ENV HOSTNAME=0.0.0.0
ENV DATA_DIR=/app/data
ENV SPA_DIR=/app/web/dist
# `RuntimeConfig::app_version` reads this env var; the build arg alone only
# labels the image, which made `/api/version` report the checked-in product version.
ENV APP_VERSION=${APP_VERSION}
# `nobody` has no home in Alpine. Pointing HOME at the writable data dir keeps
# the `~/.5router` fallback from silently relocating data to /tmp.
ENV HOME=/app/data

# Node binary is kept only for the optional pxpipe/playwright helper that shells
# out to `node`; the HTTP server itself is the Rust binary.
RUN apk add --no-cache nodejs su-exec ffmpeg

COPY --from=builder /usr/local/bin/5router-server /app/5router-server
COPY --from=web /app/web/dist ./web/dist
COPY package.json ./package.json

RUN mkdir -p /app/data && chown -R nobody:nobody /app \
 && printf '#!/bin/sh\n# A bind-mounted $DATA_DIR arrives owned by the host UID; make it writable\n# before dropping privileges, as the 9Router image did.\nchown -R nobody:nobody /app/data 2>/dev/null\nexec su-exec nobody "$@"\n' > /entrypoint.sh \
 && chmod +x /entrypoint.sh

EXPOSE 60606

ENTRYPOINT ["/entrypoint.sh"]
CMD ["/app/5router-server"]
