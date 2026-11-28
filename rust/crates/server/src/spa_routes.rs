//! Generated from `src/app/**/page.js` by `tests/compat/gen-spa-routes.mjs`.
//! Do not edit by hand — run that script after adding a page; `--check` fails
//! when this file is stale.

/// Every URL the App Router answers with a page, in sorted order. `*` is one
/// dynamic segment (`[toolId]`, `[kind]`, `[id]`). A shell path outside this
/// list is a 404 — with the shell body, so the client still draws its 404.
pub const SPA_ROUTES: &[&str] = &[
    "/",
    "/callback",
    "/dashboard",
    "/dashboard/basic-chat",
    "/dashboard/cli-tools",
    "/dashboard/cli-tools/*",
    "/dashboard/combos",
    "/dashboard/console-log",
    "/dashboard/endpoint",
    "/dashboard/media-providers/*",
    "/dashboard/media-providers/*/*",
    "/dashboard/media-providers/combo/*",
    "/dashboard/media-providers/web",
    "/dashboard/mitm",
    "/dashboard/profile",
    "/dashboard/providers",
    "/dashboard/providers/*",
    "/dashboard/providers/new",
    "/dashboard/proxy-pools",
    "/dashboard/pxpipe",
    "/dashboard/quota",
    "/dashboard/settings/pricing",
    "/dashboard/skills",
    "/dashboard/token-saver",
    "/dashboard/translator",
    "/dashboard/usage",
    "/landing",
    "/login",
];

/// The routes Next prerenders, so a non-GET gets `405` + `Allow: GET, HEAD`
/// (`base-server.js`). A dynamic route is rendered per request and takes any
/// method, which is why this is a separate list and not "every route above".
pub const PRERENDERED_ROUTES: &[&str] = &[
    "/callback",
    "/dashboard",
    "/dashboard/basic-chat",
    "/dashboard/cli-tools",
    "/dashboard/combos",
    "/dashboard/endpoint",
    "/dashboard/media-providers/web",
    "/dashboard/mitm",
    "/dashboard/profile",
    "/dashboard/providers",
    "/dashboard/providers/new",
    "/dashboard/proxy-pools",
    "/dashboard/pxpipe",
    "/dashboard/quota",
    "/dashboard/settings/pricing",
    "/dashboard/skills",
    "/dashboard/token-saver",
    "/dashboard/translator",
    "/dashboard/usage",
    "/landing",
    "/login",
];
