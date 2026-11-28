# Versioning

5Router's current product version is **`0.1.0`**.

## Format

`MAJOR.MINOR.PATCH` — for example `1.0.0`, `1.0.1`, `1.1.0`, `2.0.0`.

- **MAJOR** (first number): after the stable `1.0.0`, bump when a change is
  incompatible with earlier versions. `1.4.2` → `2.0.0`.
- **MINOR** (second number, the first after the dot): bump for a new feature or
  an improvement that stays compatible. `1.0.3` → `1.1.0`. When MINOR goes up,
  PATCH resets to `0`.
- **PATCH** (third number, the second after the dot): bump for bug fixes or
  small changes that add no feature and break no compatibility.
  `1.0.0` → `1.0.1` → `1.0.2` → … → `1.0.99`.

So within a `1.0.xx` line, `1.0` stays fixed and only PATCH climbs. A compatible
feature moves MINOR and resets PATCH (`1.0.99` → `1.1.0`); an incompatible change
after the stable release moves MAJOR (`1.1.0` → `2.0.0`).

## Before 1.0.0

While the product is below `1.0.0` it is still in early development. The fixed
starting point is `0.1.0`; follow-up fixes may become `0.1.1`, `0.1.2`, …, and a
compatible feature may become `0.2.0`.

## Where the version lives

`package.json` `version` is the single source of truth for the product version.
Everything else mirrors or reads it:

| Source | How it gets the version |
| --- | --- |
| `package.json` | the source of truth |
| `cli/package.json`, `web/package.json` | kept equal to the product version |
| `web/src/shared/constants/config.js` | reads `package.json` (Vite aliases the path) |
| `src/app/api/version/route.js` | reads `package.json` |
| Rust `GET /api/version`, `--version` | `APP_VERSION` env, else reads `package.json`, else `config::DEFAULT_APP_VERSION` |
| `rust/crates/server/src/config.rs` `DEFAULT_APP_VERSION` | literal fallback, must mirror `package.json` |
| `Dockerfile` `ARG APP_VERSION` default | build proxy default, must mirror `package.json`; CI overrides it with the release tag |
| Docker Compose | builds from the repository; no version pin |

When you bump the product version, update `package.json`, `cli/package.json`,
`web/package.json`, the matching lockfiles, `DEFAULT_APP_VERSION`, and the
`Dockerfile` `APP_VERSION` default together so the compiled, displayed and
returned values stay consistent.

## Not product versions

Do not change these when the product version moves:

- dependency, schema, protocol, database or toolchain versions;
- upstream 9Router history carried over in `CHANGELOG.md`;
- provider/model client versions embedded in headers or User-Agents (Kiro,
  Antigravity, MiMo, Qoder, …);
- versions inside test fixtures that do not represent the product.
