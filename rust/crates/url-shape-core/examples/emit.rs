//! Emits `url-shape-core` results for
//! `tests/compat/next-trailing-slash-crosscheck.mjs`, which replays each input
//! through Next's own `parseRelativeUrl` / `normalizeRepeatedSlashes`.
//!
//!   cargo run -q -p url-shape-core --example emit

use serde_json::{json, Map, Value};
use url_shape_core::*;

fn main() {
    let mut out = Map::new();

    let dots = [
        "/a/./b/",
        "/a/%2e/b/",
        "/a/../b/",
        "/a/%2e%2e/b/",
        "/a//b/",
        "//a/",
        "/a/b//",
        "/a/b/c/",
        "/a",
        "/",
        "/a/",
        "/a/%2F",
        "/a%2F",
        "/a//",
        "/a///",
        "//",
        "//a//b",
        "/a//b//",
        "/a//b",
        "/a/%2e%2e//",
        "/a//../b",
        "/../a",
        "/a/../../b",
        "/a/b/..",
        "/a/b/.",
        "/a//..",
        "/%2e%2e/a",
        "/./a",
        "/a/.",
        "/a/./",
        "/.",
        "/..",
        "/%2E%2E/a",
        "/a/.%2e/b",
        "/a/%2e./b",
        // Paths the router actually serves
        "/dashboard/",
        "/login/",
        "/api/keys/",
        "/_next/static/chunks/",
        "/favicon.svg/",
        "/providers/openai.png/",
        "/manifest.webmanifest/",
        "/dashboard/usage/",
        "/dashboard/providers/claude/",
        "/dashboard/cli-tools/claude/",
    ];
    out.insert(
        "dotSegments".into(),
        Value::Array(
            dots.iter()
                .map(|p| json!({ "in": p, "out": normalize_dot_segments(p) }))
                .collect(),
        ),
    );

    let repeats = [
        "/a//b//",
        "//a/",
        "///a/",
        "/a\\",
        "/a\\\\",
        "/\\a/",
        "/a//b/?q=1&r=2",
        "/a//?q=/x/",
        "/a//?q=1?z=2",
        "//api/keys",
        "///api/keys",
        "//dashboard/?a=b",
        "/a//",
        "//",
        "/a//b//c//d",
        "/dashboard///usage//",
        "/a\\b//c",
    ];
    out.insert(
        "repeatedSlashes".into(),
        Value::Array(
            repeats
                .iter()
                .map(|u| json!({ "in": u, "out": normalize_repeated_slashes(u) }))
                .collect(),
        ),
    );

    let trailing = [
        "/",
        "//",
        "/a",
        "/a/",
        "/a//",
        "/dashboard/",
        "/api/keys/",
        "/a/b/",
        "/a/b",
    ];
    out.insert(
        "trailingSlash".into(),
        Value::Array(
            trailing
                .iter()
                .map(|p| {
                    json!({
                        "in": p,
                        "matches": has_trailing_slash(p),
                        "destination": strip_one_trailing_slash(p),
                    })
                })
                .collect(),
        ),
    );

    println!("{}", serde_json::to_string(&Value::Object(out)).unwrap());
}
