#!/usr/bin/env node
// Crosscheck for `kiro-executor-core`'s `is_short_future_action` against the
// live `isShortFutureAction` in `open-sse/executors/kiro.js`.
//
//   node tests/compat/kiro-executor-short-final-crosscheck.mjs
//
// `isShortFutureAction` is module-private, so the oracle reaches it by running
// `readIntegrityAttempt`'s verdict path: a one-event stream whose only content is
// the candidate text yields `kind: "short_final"` exactly when the predicate
// fires. That keeps the JS as the source of truth without copying the regexes.
import path from "node:path";
import { register } from "node:module";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "src");

Date.now = () => 1_700_000_000_000;

register(
  `data:text/javascript,${encodeURIComponent(`
import { existsSync } from "node:fs";
export async function resolve(specifier, context, nextResolve) {
  if (specifier.startsWith("@/")) {
    const base = ${JSON.stringify(SRC)} + "/" + specifier.slice(2);
    return nextResolve(existsSync(base + ".js") ? base + ".js" : base, context);
  }
  if (specifier.startsWith(".") && !/\\.[cm]?js$/.test(specifier)) {
    const candidate = new URL(specifier + ".js", context.parentURL);
    if (existsSync(candidate.href)) return nextResolve(candidate.href, context);
    if (existsSync(candidate)) return nextResolve(candidate.href, context);
  }
  return nextResolve(specifier, context);
}
`)}`
);

const { KiroExecutor } = await import(path.join(REPO, "open-sse/executors/kiro.js"));
const { encodeEventFrame } = await import(path.join(REPO, "open-sse/utils/awsEventStream.js"));

const executor = new KiroExecutor();

const frame = (eventType, payload) =>
  encodeEventFrame(
    {
      ":message-type": "event",
      ":event-type": eventType,
      ":content-type": "application/json",
    },
    payload
  );

/**
 * Drive `readIntegrityAttempt` for `text` and report which verdict the oracle
 * reaches. `short_final` is the signal we compare; `complete` means the
 * predicate did not fire.
 */
function scriptedResponse(text) {
  const body = new ReadableStream({
    start(controller) {
      controller.enqueue(new Uint8Array(frame("assistantResponseEvent", { content: text })));
      controller.enqueue(new Uint8Array(frame("messageStopEvent", { stopReason: "end_turn" })));
      controller.close();
    },
  });
  return new Response(body, { status: 200 });
}

async function verdictFor(text) {
  // A stream can only be read once, so each call gets its own Response.
  const attempt = await executor.readIntegrityAttempt(
    scriptedResponse(text),
    "claude-sonnet-4.5",
    { maxBytes: 8 * 1024 * 1024, ttftTimeoutMs: 5000, stallTimeoutMs: 5000 },
    "initial"
  );
  return attempt.kind;
}

// Inputs chosen to hit every branch of the predicate: each of the seven regexes
// alone, both English/Chinese result-clause escapes, the length bound, the
// observed-trailing signature, the `’` → `'` normalisation, and the ASCII-`\b`
// boundary cases that a Unicode-aware port would get wrong.
const INPUTS = [
  "",
  "   ",
  "...",

  // English future action, no result clause => short_final.
  "I will verify the checksum",
  "let me check that",
  "Next, I will test it",
  "then I need to confirm",
  "I am going to investigate",
  "I'll trace the request",

  // English future action WITH a result clause => not short_final.
  "I will verify: status is green",
  "let me check that. The response returned 200",
  "I will confirm\nfound the bug",
  "let me verify the deployment response was ok",

  // Future action, but a completed-final marker wins => not short_final.
  "I will verify the done state",
  "let me check completed work",
  "I will confirm the summary",

  // Future action, but result evidence wins => not short_final.
  "I will check because the build failed",
  "let me confirm what was found",

  // Future action, but the user is being waited on => not short_final.
  "I will verify after you approve",
  "let me check once you confirm",
  "I will continue when you provide it",
  "let me test your approval first",

  // Chinese future action with no result clause => short_final.
  "我將會確認這個問題",
  "接著我會檢查",
  "接下來我將測試",
  "我只再查一次",
  "現在，我會驗證",

  // Chinese future action WITH a result clause => not short_final.
  "我會確認。結果是正常的",
  "我將檢查，狀態為成功",

  // Length bound (KIRO_SHORT_FINAL_MAX_CHARS = 800).
  "I will verify " + "x".repeat(800),
  "I will verify " + "x".repeat(760),
  "我將確認 " + "確".repeat(795),
  "我將確認 " + "確".repeat(799),

  // Observed whole-response signature.
  "目前證據顯示" + "分析".repeat(50) + "。最後補查 504 access log，確認 host／路徑與是否為集中流量。",
  "目前證據顯示" + "分析".repeat(50) + "。最後補查 504 access log，確認 host/路徑與是否為集中流量",

  // `’` → `'` normalisation makes this a future action.
  "I’ll verify the checksum",

  // ASCII word-boundary cases: a Unicode-aware `\b` would treat these as
  // boundaries and match, while ECMAScript's does not require... and vice versa.
  "nextI will verify",
  "thensomething let me check",
  "let me check the status is green",
  "I will verify5",
  "ﬁnd found",

  // Plain finished text.
  "The answer is 42.",
  "All checks passed.",
  "修復完成",
  "已驗證通過",
];

let fail = 0;
let checked = 0;
const eq = (name, rustValue, jsValue) => {
  checked++;
  if (rustValue !== jsValue) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(jsValue)}\n  rust: ${JSON.stringify(rustValue)}`);
  }
};

const expected = [];
for (const input of INPUTS) {
  expected.push((await verdictFor(input)) === "short_final");
}

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "kiro-executor-core", "--example", "emit_short_final"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["pipe", "pipe", "inherit"],
      input: JSON.stringify(INPUTS),
    }
  )
);

INPUTS.forEach((input, index) => {
  eq(
    `input ${index}: ${JSON.stringify(input.slice(0, 60))}`,
    rust.verdicts[index],
    expected[index]
  );
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
