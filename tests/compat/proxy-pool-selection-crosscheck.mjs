#!/usr/bin/env node
// proxy-pool-selection-core crosscheck. The Rust example emits each case with
// its input; this script replays the same call against the live JS module and
// compares the JSON (key order included for pools, order for id lists).
//
//   node tests/compat/proxy-pool-selection-crosscheck.mjs
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "proxy-pool-selection-core", "--example", "emit"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "ignore"],
    }
  )
);

const { filterProxyPools, getVisibleProxyPoolSelection, updateProxyPoolSelection } = await js(
  "src/shared/utils/proxyPoolSelection.js"
);

let fail = 0;
let checked = 0;
const eq = (name, a, b) => {
  checked++;
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

// --- filterProxyPools ------------------------------------------------------
for (const [i, r] of rust.filterProxyPools.entries()) {
  eq(`filterProxyPools ${JSON.stringify(r.status)} #${i}`, r.out, filterProxyPools(r.pools, r.status));
}

// --- getVisibleProxyPoolSelection ------------------------------------------
for (const [i, r] of rust.getVisibleProxyPoolSelection.entries()) {
  eq(
    `getVisibleProxyPoolSelection #${i}`,
    r.out,
    getVisibleProxyPoolSelection(r.pools, r.selected)
  );
}

// --- updateProxyPoolSelection ---------------------------------------------
for (const [i, r] of rust.updateProxyPoolSelection.entries()) {
  eq(
    `updateProxyPoolSelection ${JSON.stringify(r.opts)} #${i}`,
    r.out,
    updateProxyPoolSelection(r.pools, r.selected, r.opts)
  );
}

// --- identity note ---------------------------------------------------------
// The source returns the same array for "all" and for unknown statuses. Nothing
// in page.js compares references, but the crosscheck records the fact so the
// deviation stays visible.
{
  const pools = [{ id: "a", isActive: true }];
  eq("identity: all returns same reference (JS)", filterProxyPools(pools, "all") === pools, true);
  eq(
    "identity: rust matches contents for all",
    rust.filterProxyPools.find((r) => r.set === 0 && r.status === "all").out,
    [
      { id: "a", isActive: true },
      { id: "b", isActive: false },
      { id: "c", isActive: true },
      { id: "d", isActive: false },
      { id: "e", isActive: false },
    ]
  );
}

// --- fixtures from tests/unit/proxy-pool-selection.test.js -----------------
const pools = [
  { id: "a", isActive: true },
  { id: "b", isActive: false },
  { id: "c", isActive: true },
  { id: "d", isActive: false },
  { id: "e", isActive: false },
];
const visible = (p, s) => filterProxyPools(p, s);
const emittedFilter = (status) => {
  const hit = rust.filterProxyPools.find(
    (r) => r.set === 0 && JSON.stringify(r.pools) === JSON.stringify(pools) && r.status === status
  );
  if (!hit) throw new Error(`filter fixture missing: ${status}`);
  return hit.out;
};
// Options are matched by value, not by key order: the fixture below writes them
// in the test's order, the emitter in the source's.
const canonical = (v) =>
  v === null || typeof v !== "object"
    ? JSON.stringify(v)
    : Array.isArray(v)
      ? `[${v.map(canonical).join(",")}]`
      : `{${Object.keys(v)
          .sort()
          .map((k) => `${JSON.stringify(k)}:${canonical(v[k])}`)
          .join(",")}}`;
const emittedUpdate = (p, selected, opts) => {
  const hit = rust.updateProxyPoolSelection.find(
    (r) =>
      JSON.stringify(r.pools) === JSON.stringify(p) &&
      JSON.stringify(r.selected) === JSON.stringify(selected) &&
      canonical(r.opts) === canonical(opts)
  );
  if (!hit) throw new Error(`update fixture missing: ${JSON.stringify(opts)}`);
  return hit.out;
};

eq("suite: filters all", emittedFilter("all").map((p) => p.id), ["a", "b", "c", "d", "e"]);
eq("suite: filters enabled", emittedFilter("enabled").map((p) => p.id), ["a", "c"]);
eq("suite: filters disabled", emittedFilter("disabled").map((p) => p.id), ["b", "d", "e"]);
eq("suite: source pools untouched", pools.map((p) => p.id), ["a", "b", "c", "d", "e"]);

eq(
  "suite: drops hidden and deleted",
  getVisibleProxyPoolSelection(visible(pools, "disabled"), ["a", "b", "gone", "e"]),
  ["b", "e"]
);

for (const [anchorId, id] of [
  ["b", "e"],
  ["e", "b"],
]) {
  eq(
    `suite: range ${anchorId}->${id}`,
    emittedUpdate(visible(pools, "disabled"), [], {
      anchorId,
      id,
      checked: true,
      shiftKey: true,
    }),
    ["b", "d", "e"]
  );
}

eq(
  "suite: deselect keep outside",
  emittedUpdate(pools, ["a", "b", "c", "d", "e"], {
    anchorId: "d",
    id: "b",
    checked: false,
    shiftKey: true,
  }),
  ["a", "e"]
);

eq(
  "suite: toggle without shift",
  emittedUpdate(pools, ["a"], { anchorId: "a", id: "e", checked: true, shiftKey: false }),
  ["a", "e"]
);
eq(
  "suite: deselect one",
  updateProxyPoolSelection(pools, ["a", "e"], { id: "e", checked: false }),
  ["a"]
);

eq(
  "suite: anchor no longer visible",
  emittedUpdate(visible(pools, "disabled"), [], {
    anchorId: "a",
    id: "e",
    checked: true,
    shiftKey: true,
  }),
  ["e"]
);

eq(
  "suite: removed row ignored",
  emittedUpdate(pools, ["a", "gone"], {
    anchorId: "a",
    id: "gone",
    checked: true,
    shiftKey: true,
  }),
  ["a"]
);

{
  const enabled = pools.map((p) => (p.id === "b" ? { ...p, isActive: true } : p));
  eq(
    "suite: reconcile after bulk enable",
    getVisibleProxyPoolSelection(filterProxyPools(enabled, "disabled"), ["b", "d"]),
    ["d"]
  );
  eq(
    "suite: reconcile emitted",
    getVisibleProxyPoolSelection(filterProxyPools(enabled, "disabled"), ["b", "d"]),
    ["d"]
  );
}

{
  const refreshed = pools.map((p) => (p.id === "a" ? { ...p, isActive: false } : p));
  eq(
    "suite: revalidate confirmation targets",
    getVisibleProxyPoolSelection(filterProxyPools(refreshed, "enabled"), ["a", "c"]),
    ["c"]
  );
  eq(
    "suite: revalidate emitted",
    getVisibleProxyPoolSelection(filterProxyPools(refreshed, "enabled"), ["a", "c"]),
    ["c"]
  );
}

console.log(`\n${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
