# Reproducible UI-baseline runner. The browser build decides the pixels, so the
# image pins it; capture.mjs records the same revision in golden/meta.json and
# refuses to compare against a golden captured with a different one.
#
#   docker build -t 9r-ui-baseline tests/ui-baseline
#   docker run --rm -v "$PWD:/repo" -w /repo 9r-ui-baseline \
#     node tests/ui-baseline/capture.mjs --runs 3
#   docker run --rm -v "$PWD:/repo" -w /repo 9r-ui-baseline \
#     node tests/ui-baseline/capture.mjs --compare tests/ui-baseline/golden/run1
#
# Node 24.21.0 / playwright-core 1.65.1 / chromium 1255 (159.0.8154.6) / sharp 0.35.5
FROM node:24.21.0-bookworm-slim

# Chromium (Ozone/headless) needs these at runtime; fonts come from the image so
# text metrics match, and fc-list below proves they loaded.
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates fonts-liberation fonts-dejavu-core fontconfig \
      libasound2 libatk-bridge2.0-0 libatk1.0-0 libatspi2.0-0 libcairo2 libcups2 \
      libdbus-1-3 libdrm2 libexpat1 libgbm1 libglib2.0-0 libnspr4 libnss3 \
      libpango-1.0-0 libx11-6 libxcb1 libxcomposite1 libxdamage1 libxext6 \
      libxfixes3 libxkbcommon0 libxrandr2 libxshmfence1 procps sqlite3 \
    && rm -rf /var/lib/apt/lists/*

ENV PLAYWRIGHT_BROWSERS_PATH=/ms-playwright \
    PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1 \
    TZ=UTC

RUN mkdir -p /ms-playwright && \
    npx --yes playwright-core@1.65.1 install --with-deps chromium

WORKDIR /repo
CMD ["node", "tests/ui-baseline/capture.mjs", "--runs", "3"]
