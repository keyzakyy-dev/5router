# UI interaction audit — read-only, five routes

Follow-up to `compare-report.md`, which covered **static** parity only. The golden set there has
six routes, but `/dashboard/endpoint` got **no interaction probe** here, so this audit covers
**five**: `/dashboard`, `/dashboard/cli-tools`, `/dashboard/cli-tools/claude`,
`/dashboard/quota`, `/dashboard/console-log`. This audit exercises the
interactions that can be reproduced **without writing data, configuration, credentials or server
state**, and records Next-vs-SPA results per interaction.

- Golden side: real Next server (`node custom-server.js`) on **20130**.
- Candidate side: `vite preview` on **20130** with `/api` proxied to a second Next on 20141.
- Same fixture: a copy of the spike SQLite db (`db/data.sqlite` sha256
  `2d0baeb1f83610e8f6031c410e1024a6bce8134f763f07bcd7f467ed16a90744`, verified identical before
  and after every run), same `INITIAL_PASSWORD=spike-test-pw`, `TZ=UTC`.
- Port parity is mandatory (`/dashboard` renders `127.0.0.1:<port>/v1`), so both sides ran on 20130,
  sequentially.
- Clipboard is stubbed (`navigator.clipboard.writeText` → `window.__clip`); off-origin requests are
  aborted; every request whose method is not GET is logged.

## Transport check (both sides, every run)

`non-GET requests: none`, excluding the single `POST /api/auth/login` used to obtain the cookie.
No off-origin request was attempted. Nothing was written.

## Tested interactions

18 probes on each side. "Sama" = the recorded fields are byte-identical between Next and SPA.

| # | Route | Interaction | Result | Evidence |
|---|---|---|---|---|
| 1 | `/dashboard` | baseline render | **sama** | full `bodyText` identical, `modalCount 0`, `dark false` |
| 2 | `/dashboard` | reveal API key | **sama** | masked `sk-1e9•••••949c` → `sk-1e90ac866a1a1b3a-q18urz-6203949c`, icon `visibility_off`; toggle back restores mask |
| 3 | `/dashboard` | copy API key | **sama** | `clip = ["sk-1e90ac866a1a1b3a-q18urz-6203949c"]`, icon flips to `check` |
| 4 | `/dashboard` | copy local endpoint | **sama** | `clip = ["http://127.0.0.1:20130/v1"]`, icon `check` |
| 5 | `/dashboard` | Create Key modal open → Esc | **sama** | open: `modalCount 1`, `body.overflow hidden`, text `✕ Create API Key Key Name Create Cancel`; after Esc: `modalCount 0`, `overflow ""` |
| 6 | `/dashboard` | Create Key modal → overlay click | **sama** | `modalCount 0`, `overflow ""` after closing |
| 7 | `/dashboard` | Tab focus order (18 stops) | **sama** | identical sequence: 13 `<a>` in sidebar order, then `Media Providers` toggle, then `Donate`, `Switch to dark mode`, `Language` |
| 8 | `/dashboard` | mobile drawer open / overlay close / Esc | **sama** | `x: -288 → 0 → -288`, `translate: -100% → 0px → -100%`, overlay mount/unmount identical |
| 9 | `/dashboard` | theme toggle | **sama** | `html.dark false → true`, `body bg rgb(26, 26, 26)` both sides |
| 10 | `/dashboard/cli-tools` | baseline render | **sama** | full text incl. per-tool status badges |
| 11 | `/dashboard/cli-tools` | open Claude card → back | **sama** | both arrivals and both returns identical (`<Link>`, no reload diff) |
| 12 | `/dashboard/cli-tools/claude` | baseline render | **sama** | full text incl. resolved model aliases |
| 13 | `/dashboard/cli-tools/claude` | type model alias + clear | **sama** | typed `test-provider/test-model`, clear button present (1), cleared to `""` |
| 14 | `/dashboard/cli-tools/claude` | Manual Config modal + copy | **sama** | full JSON text identical; `clip[0]` identical prefix; modal stayed open (`closed 0`) |
| 15 | `/dashboard/quota` | baseline render | **sama** | `No Providers Connected` on both |
| 16 | `/dashboard/console-log` | baseline render | **berbeda (non-UI)** | see gap 1 — only the SQLite **file path string** differs |
| 17 | `/dashboard` | Enable-tunnel button click | **sama** | both sides refuse to open a modal and render the same inline error (see "tidak dapat diuji") |
| 18 | `/dashboard/cli-tools/claude` | How-to-Install toggle | **tidak dapat diuji** | see below |

Two probes needed a selector fix after the first run (the first pass errored on both sides
identically — `locator.click` timeout — which is a harness bug, not a UI difference). Rows 4 and 8
are the corrected re-runs; rows 1–3, 5–6, 10–15 are first-pass passes.

## Skipped for safety (not exercised)

Every one of these writes data or calls out, and was identified in the handler audit:

| Component | Control | Handler |
|---|---|---|
| `EndpointPageClient` | Create Key submit | `POST /api/keys` |
| `EndpointPageClient` | delete key | `DELETE /api/keys/:id` |
| `EndpointPageClient` | Restrict access toggle | `PUT /api/keys/:id` |
| `EndpointPageClient` | Require API key switch | `PATCH /api/settings` |
| `EndpointPageClient` | Start Tunnel | `POST /api/tunnel/*` |
| `EndpointPageClient` | Disable Tunnel | `POST /api/tunnel/*` |
| `EndpointPageClient` | Tailscale enable / disable / auth | `POST /api/tunnel/*`, `window.open(tsAuthUrl)` |
| `EndpointPageClient` | Tailscale status refresh | `GET /api/tunnel/tailscale-check` (server-side probe of an external CLI) |
| `EndpointPageClient` | tunnel reachability ping | `fetch(..., { mode: "no-cors" })` — outbound |
| `Header` | language switcher | `POST /api/locale` |
| `ConsoleLogClient` | `Clear` | `DELETE /api/translator/console-logs` |
| `ClaudeToolCard` | `Apply` / `Reset` | `POST` / `DELETE /api/cli-tools/claude-settings` |
| `ClaudeToolCard` | `Filter naming` | `PATCH /api/settings` |
| `ProviderLimits` (quota) | every toolbar control | `POST /api/usage/*-reset`, `PUT`/`DELETE /api/providers/:id`, `PATCH /api/settings` |

`ClaudeToolCard`'s one-M-context toggle is pure local state and was classified safe, but was not
exercised — recorded as untested rather than assumed.

## Not testable with this fixture

- **`How to Install` (row 18).** The button lives only in the `!claudeStatus.installed` branch
  (`ClaudeToolCard.js:327`). The fixture's Claude CLI probe reports `installed`, so the branch never
  renders — 0 occurrences of `How to Install`, `Hide` or `Installation Guide` in the frozen golden
  DOM and in the live DOM on both sides. Unreachable by fixture, not skipped by policy.
- **Enable-tunnel modal open/close (row 17).** The click is guarded by `isLoginUnsafe`
  (`EndpointPageClient.js:826`); the fixture still has the default dashboard password, so both
  sides short-circuit to `Security required: Change the default dashboard password before
  activating the tunnel.` and never open the modal. The guard's rendering is identical; the modal
  body itself is unverified.
- **Quota toolbar** (filters, bulk toggles, auto-refresh, refresh-all). With no providers connected
  the page renders only the empty state, so those controls do not exist in the DOM on either side.

## Parity gaps

| # | Gap | Risk | Notes |
|---|---|---|---|
| 1 | `console-log` prints the resolved SQLite path: Next `…/next-ui/db/data.sqlite`, SPA `…/next-api/db/data.sqlite` | **none** | Both sides ran against *different copies* of the same fixture on purpose. With one shared `DATA_DIR` the string is identical. Not a UI difference. |
| 2 | Invalid `toolId` returns **404** from Next and **200** from the SPA (carried over from `compare-report.md`) | **medium** for status-branching clients (`curl -f`, crawlers, monitors); **none** for the rendered UI | Needs a server-side route table to close, not a UI change. |
| 3 | Esc does not close the mobile drawer on **either** side | none (parity) | Identical behaviour, recorded so it is not mistaken for a gap. |

## Recommendations

1. Re-run this exact harness with a fixture that has `installed: false` for the Claude CLI and a
   non-default dashboard password, so rows 17 and 18 become testable. Both are fixture-gated, not
   blocked by code.
2. Keep the transport assertion (`non-GET requests: none`) in any future interaction sweep — it is
   what makes a read-only claim verifiable rather than asserted.
3. Treat gap 2 as the only real divergence found here, and it is a transport/status gap, not a UI
   one.

## Reproduce

```bash
# Next on 20130 (golden side)
DATA_DIR=/tmp/b13/next-ui PORT=20130 HOSTNAME=127.0.0.1 TZ=UTC \
INITIAL_PASSWORD=spike-test-pw JWT_SECRET=spike-jwt-secret-0123456789abcdef \
API_KEY_SECRET=spike-api-key-secret DISABLE_BACKGROUND_TOKEN_REFRESH=1 node custom-server.js
```

```bash
# SPA on 20130 (candidate side) — a second Next instance must be on 20141 for /api
cd web && NEXT_ORIGIN=http://127.0.0.1:20141 npx vite preview --port 20130 --strictPort
```

```bash
ORIGIN=http://127.0.0.1:20130 node /tmp/b13/audit.mjs /tmp/b13/<side>.json
ORIGIN=http://127.0.0.1:20130 node /tmp/b13/probe3.mjs /tmp/b13/p3-<side>.json
ORIGIN=http://127.0.0.1:20130 node /tmp/b13/probe4.mjs /tmp/b13/p4-<side>.json
```

## Audit-side state verification

- `git rev-parse HEAD` before and after: `5ae63d22847e07042e235b40e1d926b65e509013` (unchanged).
- `git status --porcelain` before and after: `?? tests/ui-baseline/` and `?? web/` only;
  sha256 of the porcelain output `20fe0e5c…50a25ac` identical.
- No staged changes, no unstaged tracked changes, stash count 0.
- All 307 pre-existing files under `tests/ui-baseline/` re-hashed after the audit: **identical**.
  This report is the only new file.
- All three fixture copies: `db/data.sqlite` sha256 unchanged.

## Limitations

- Two of the four "modal" surfaces in this build could not be opened safely or at all (see above);
  their bodies are unverified.
- One fixture, one viewport per interaction (390×844 for the drawer, 1440×900 otherwise); no
  tablet pass.
- Interactions on routes outside the five (`providers`, `combos`, `translator`, `skills`, `usage`,
  `mitm`, `proxy-pools`, `profile`, `token-saver`, `pxpipe`, media) were **not** audited.
- A same-shape render on both sides is evidence of parity for that interaction; it is not proof that
  the interaction's *effect* (what it would write on submission) is correct.
