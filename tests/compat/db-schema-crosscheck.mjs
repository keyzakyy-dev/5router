#!/usr/bin/env node
// db-core `schema` crosscheck: `SCHEMA_VERSION`, `PRAGMA_SQL`, `TABLES` and
// `buildCreateTableSql` against the live `src/lib/db/schema.js`.
//
//   node tests/compat/db-schema-crosscheck.mjs
//
// Everything is compared as full text, not as lengths or "semantic" equality:
// the contract is that `sqlite_master.sql` written from the Rust tables is the
// same bytes the JS writes today (see `--db-dump` in MIGRATION_PLAN.md §4.1).
import path from "node:path";
import fs from "node:fs";
import os from "node:os";
import { execFileSync, spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const schema = await js("src/lib/db/schema.js");

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "db-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

// --- SCHEMA_VERSION ---------------------------------------------------------
eq("SCHEMA_VERSION", rust.schemaVersion, schema.SCHEMA_VERSION);
eq("SCHEMA_VERSION is an integer", typeof rust.schemaVersion, "number");
eq("SCHEMA_VERSION is not coerced to float", rust.schemaVersion === 2, true);

// --- PRAGMA_SQL, full string ------------------------------------------------
// Compared with `===`, so a dropped leading newline, a changed separator or a
// reordered statement all fail here. The source is a template literal that opens
// with a newline; the comparison is deliberately not trimmed.
eq("PRAGMA_SQL (full string)", rust.pragmaSql, schema.PRAGMA_SQL);
eq("PRAGMA_SQL length", rust.pragmaSql.length, schema.PRAGMA_SQL.length);
eq(
  "PRAGMA_SQL statement order",
  rust.pragmaSql.split("\n").filter(Boolean),
  schema.PRAGMA_SQL.split("\n").filter(Boolean)
);

// --- TABLES: order, columns, presence flags --------------------------------
const jsNames = Object.keys(schema.TABLES);
const rustNames = rust.tables.map((t) => t.name);

eq("TABLE ORDER (names)", rustNames, jsNames);
eq("TABLES count", rustNames.length, jsNames.length);

for (const name of jsNames) {
  const jsDef = schema.TABLES[name];
  const rustDef = rust.tables.find((t) => t.name === name);
  if (!rustDef) {
    fail++;
    console.log(`FAIL missing table ${name}`);
    continue;
  }
  // Column names *and* their definitions, in source order.
  eq(`${name} columns (order + text)`, rustDef.columns, Object.entries(jsDef.columns));

  // `indexes` absent vs `[]`: presence is its own assertion, so an empty array
  // on the Rust side cannot silently stand in for a missing key.
  eq(`${name} hasIndexes`, rustDef.hasIndexes, "indexes" in jsDef);
  if (rustDef.hasIndexes !== ("indexes" in jsDef)) {
    // `eq` already reported it; skip the value comparison, which would be noise.
    continue;
  }
  eq(`${name} indexes`, rustDef.indexes, jsDef.indexes ?? null);

  eq(`${name} hasPrimaryKey`, rustDef.hasPrimaryKey, "primaryKey" in jsDef);
  if (rustDef.hasPrimaryKey !== ("primaryKey" in jsDef)) continue;
  eq(`${name} primaryKey`, rustDef.primaryKey, jsDef.primaryKey ?? null);

  // Full SQL, byte for byte — including where `PRIMARY KEY` lands.
  eq(`${name} buildCreateTableSql`, rustDef.sql, schema.buildCreateTableSql(name, jsDef));
}

// --- unicode / case in table names -----------------------------------------
// SQLite matches table names case-insensitively, but `sqlite_master.name` keeps
// the declared spelling, so the lookup must stay exact.
eq("lookup _meta by name", rust.metaLookup.byName, schema.TABLES._meta.columns ? Object.keys(schema.TABLES._meta.columns)[0] : null);
eq("lookup is case-sensitive", rust.metaLookup.caseSensitive, true);
eq("lookup of a missing table", rust.metaLookup.missing, true);
eq(
  "camelCase names survive verbatim",
  rust.tables.filter((t) => /[A-Z]/.test(t.name)).map((t) => t.name),
  jsNames.filter((n) => /[A-Z]/.test(n))
);

// --- the two shapes that are easy to normalise away -------------------------
{
  // `kv` is the only table with a standalone primaryKey: it must be appended
  // after the columns, not folded into the last column definition.
  const kvSql = rust.tables.find((t) => t.name === "kv").sql;
  eq("kv keeps PRIMARY KEY last", kvSql.endsWith(", PRIMARY KEY (scope, key))"), true);
  eq("kv SQL has no inline composite key", kvSql.includes("value TEXT NOT NULL PRIMARY KEY"), false);

  // `settings` keeps the spaces inside its CHECK clause.
  const settingsSql = rust.tables.find((t) => t.name === "settings").sql;
  eq("settings keeps CHECK (id = 1)", settingsSql.includes("CHECK (id = 1)"), true);

  // Tables without `indexes` are exactly the three we expect — a guard against a
  // future edit turning `absent` into `[]` on either side.
  eq(
    "tables with absent indexes",
    rust.tables.filter((t) => !t.hasIndexes).map((t) => t.name),
    jsNames.filter((n) => !("indexes" in schema.TABLES[n]))
  );
}

// --- real SQLite: dump built from Rust schema vs dump built from JS schema ---
// Runs only when `sqlite3` is on PATH; otherwise it is reported as skipped
// rather than silently passing. No production caller is touched: the databases
// live in a temp dir and are removed at the end.
function buildAndDump(statements) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "9r-schema-"));
  const sqlFile = path.join(dir, "build.sql");
  const dbFile = path.join(dir, "data.sqlite");
  try {
    fs.writeFileSync(
      sqlFile,
      schema.PRAGMA_SQL + statements.map(terminate).join("\n") + "\n"
    );
    const built = spawnSync("sqlite3", [dbFile], {
      input: fs.readFileSync(sqlFile, "utf8"),
      encoding: "utf8",
    });
    if (built.status !== 0) return { error: built.stderr.trim() };
    const dumped = spawnSync("sqlite3", [dbFile, ".dump"], { encoding: "utf8" });
    if (dumped.status !== 0) return { error: dumped.stderr.trim() };
    return { dump: dumped.stdout };
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

// `buildCreateTableSql` returns no trailing `;` — `db.exec()` accepts a single
// statement without one. The `sqlite3` CLI does not, so the harness terminates
// every statement itself. Applied identically to both sides, so it cannot mask
// a difference in the SQL text; that text is already compared above.
const terminate = (sql) => (sql.endsWith(";") ? sql : `${sql};`);
const jsStatements = jsNames.flatMap((name) => {
  const def = schema.TABLES[name];
  return [schema.buildCreateTableSql(name, def), ...(def.indexes || [])];
});
const rustStatements = rust.tables.flatMap((t) => [t.sql, ...(t.indexes || [])]);

const haveSqlite = spawnSync("sqlite3", ["-version"]).status === 0;
if (!haveSqlite) {
  console.log("SKIP real-DB dump: sqlite3 not on PATH (not done, not passing)");
} else {
  const fromJs = buildAndDump(jsStatements);
  const fromRust = buildAndDump(rustStatements);
  eq("real DB: both builds succeeded", Boolean(fromJs.dump && fromRust.dump), true);
  if (fromJs.dump && fromRust.dump) {
    eq("real DB: .dump byte-identical", fromRust.dump, fromJs.dump);
    // Independent of the full dump: the declared column order per table.
    for (const name of jsNames) {
      const colsOf = (dump) => {
        const m = dump.match(new RegExp(`CREATE TABLE ${name} ?\\((.*)\\)`));
        return m ? m[1].split(", ").map((c) => c.split(" ")[0]) : null;
      };
      eq(`real DB: ${name} column order`, colsOf(fromRust.dump), colsOf(fromJs.dump));
    }
  }
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
