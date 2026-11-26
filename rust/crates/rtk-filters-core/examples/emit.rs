//! Emits `rtk-filters-core` results as JSON for
//! `tests/compat/rtk-filters-crosscheck.mjs`.
//!
//! Corpus: one shared list of inputs is run through every filter by both sides,
//! plus per-filter inputs. Output is a JSON object keyed by filter name, so the
//! JS side compares string-for-string.

use rtk_filters_core::*;
use serde_json::{json, Value};

fn corpus() -> Vec<String> {
    let many_lines =
        |n: usize, f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<Vec<_>>().join("\n");
    vec![
        String::new(),
        " ".to_string(),
        "\n".to_string(),
        "single line".to_string(),
        "a\nb\nc".to_string(),
        "a\na\na\nb".to_string(),
        "a\n\na".to_string(),
        "a\n\n\n\nb".to_string(),
        "## main\n M a.js\nM  b.js\n?? c.js\nMM d.js\nAU e.js".to_string(),
        "On branch dev\nmodified:   a.js\nnew file:   b.js\nboth modified:   c.js"
            .to_string(),
        "On branch dev\n\tmodified: x\n".to_string(),
        "b/2\nb/1\na/9".to_string(),
        "C:\\a\\x".to_string(),
        "plain".to_string(),
        "/x".to_string(),
        "f:1:a:b:c".to_string(),
        "f:x:y\nf: 1:y\nf:-1:y".to_string(),
        "no colons\nf:1".to_string(),
        "b.js:12:  x \na.js:7:y\nb.js:3:z".to_string(),
        "diff --git a/x.txt b/x.txt\n@@ -1,2 +1,2 @@\n-old\n+new\n context\ndiff --git a/y.txt b/y.txt\n@@ -1 +1 @@\n-a\n+b".to_string(),
        "diff --git weird".to_string(),
        "commit abc1234def\nAuthor: A <a@x>\nDate:   Mon Jan 1\n\n     the subject\n\n 2 files changed, 3 insertions(+)\n".to_string(),
        "abc1234 first\ndef5678 second\n".to_string(),
        "* abc1234 a subject\n".to_string(),
        "* abc1234 s\n|\\\n".to_string(),
        "Compiling foo v1.0\nCompiling bar v2.0\nwarning: unused\nerror[E0308]: mismatched\n  --> src/x.rs:1:2\n  |\nFinished `dev` profile".to_string(),
        "npm warn deprecated a\nnpm warn deprecated b\nnpm warn deprecated c\nnpm warn deprecated d\nBUILD SUCCESS".to_string(),
        "npm warn something\nnpm ERR! bad".to_string(),
        "[ERROR] boot\n[WARNING] w\nBUILD FAILED\n3 vulnerabilities\nadded 12 packages".to_string(),
        "just prose\nand more prose\n".to_string(),
        "-rw-r--r-- 1 user group   1024 Jan  2 03:04 a.txt\n".to_string(),
        "drwxr-xr-x 1 user group   4096 Jan  2 03:04 sub\n".to_string(),
        "drwxr-xr-x 1 user group   4096 Jan  2 03:04 node_modules\n".to_string(),
        "total 8\n-rw-r--r-- 1 u g 1048576 Jan  2  2025 big.bin\nlrwxrwxrwx 1 u g 5 Jan  2 03:04 link\n-rw-r--r-- 1 u g 0 Jan  2 03:04 noext\n".to_string(),
        "\n\n.\n├── a.txt\n└── b\n\n5 directories, 23 files\n\n".to_string(),
        "a\nmy director file\nb".to_string(),
        "Result of search in 'x' (total 3 files):\n- b/2\n- a/1\n- b/3".to_string(),
        "arbitrary\n- a/b".to_string(),
        many_lines(300, &|i| i.to_string()),
        many_lines(300, &|i| format!("  {i}|content")),
        many_lines(260, &|i| format!("l{i}")),
        many_lines(2100, &|i| format!("l{i}")),
        many_lines(15, &|i| format!("d/f{i}")),
        many_lines(15, &|i| format!("f:{i}:c{i}")),
        many_lines(150, &|i| format!("+l{i}")),
        // Odd shapes: CRLF, unicode, very long single line.
        "a\r\nb\r\n".to_string(),
        "héllo 😀\n".to_string(),
        "x".repeat(5000),
    ]
}

fn main() {
    let inputs = corpus();
    let inputs_json: Vec<Value> = inputs.iter().map(|s| json!(s)).collect();

    let as_array = |f: &dyn Fn(&str) -> String| -> Value {
        Value::Array(inputs.iter().map(|i| json!(f(i))).collect())
    };

    let mut out = json!({
        "inputs": inputs_json,
        "smartTruncate": as_array(&|i| smart_truncate(i)),
        "tree": as_array(&|i| tree(i)),
        "dedupLog": as_array(&|i| dedup_log(i)),
        "readNumbered": as_array(&|i| read_numbered(i)),
        "gitDiff": as_array(&|i| git_diff(i, 500)),
        "gitStatus": as_array(&|i| git_status(i)),
        "find": as_array(&|i| find(i)),
        "grep": as_array(&|i| grep(i)),
        "searchList": as_array(&|i| search_list(i)),
        "buildOutput": as_array(&|i| build_output(i)),
        "ls": as_array(&|i| ls(i)),
        "gitLog": as_array(&|i| git_log(i, 200)),
        // Explicit maxLines variants, since the caps are parameters.
        "gitDiffSmall": as_array(&|i| git_diff(i, 5)),
        "gitLogSmall": as_array(&|i| git_log(i, 3)),
        // Detection + the safe-apply pair: the filter name (or null) and the
        // text `safeApply` produces for it.
        "detected": Value::Array(
            inputs
                .iter()
                .map(|i| match auto_detect_filter(i) {
                    Some(d) => json!(d.filter_name()),
                    None => Value::Null,
                })
                .collect(),
        ),
        "applied": Value::Array(
            inputs
                .iter()
                .map(|i| match auto_detect_filter(i) {
                    Some(d) => json!(safe_apply(d, i)),
                    None => json!(i),
                })
                .collect(),
        ),
    });

    // --- rtk/index.js -------------------------------------------------------
    let big_tree = {
        let mut t = String::from(".\n├── a\n└── b\n");
        while t.len() < 2000 {
            t.push_str("│   └── filler line that keeps the tree shape going\n");
        }
        t
    };
    let compress_cases: Vec<Value> = vec![
        json!({"messages": [{"role": "tool", "content": big_tree}]}),
        json!({"messages": [{"role": "tool", "content": [{"type": "text", "text": big_tree}]}]}),
        json!({"messages": [{"content": [{"type": "tool_result", "content": big_tree}]}]}),
        json!({"messages": [{"content": [{"type": "tool_result", "content": [{"type": "text", "text": big_tree}]}]}]}),
        json!({"messages": [{"content": [{"type": "tool_result", "is_error": true, "content": big_tree}]}]}),
        json!({"messages": [{"content": [{"type": "tool_result", "is_error": "true", "content": big_tree}]}]}),
        json!({"messages": [{"role": "tool", "content": "tiny"}]}),
        json!({"messages": [{"role": "tool", "content": ""}]}),
        json!({"input": [
            {"type": "function_call_output", "output": big_tree},
            {"type": "function_call_output", "output": [
                {"type": "input_text", "text": big_tree},
                {"type": "text", "text": big_tree},
            ]},
        ]}),
        json!({"input": [{"type": "function_call_output", "output": [{"type": "input_text", "text": big_tree}]}]}),
        json!({"conversationState": {
            "history": [{"userInputMessage": {"userInputMessageContext": {"toolResults": [
                {"content": [{"text": big_tree}]},
                {"status": "error", "content": [{"text": big_tree}]},
                {"status": "success", "content": [{"text": big_tree}]},
            ]}}}],
            "currentMessage": {"userInputMessage": {"userInputMessageContext": {
                "toolResults": [{"content": [{"text": big_tree}]}],
            }}},
        }}),
        json!({"messages": [{}, null, {"role": "user", "content": "hi"}]}),
        json!({"other": 1}),
        json!({"messages": [{"role": "assistant", "content": [{"type": "text", "text": big_tree}]}]}),
        json!({"messages": [{"role": "tool", "content": big_tree.repeat(30)}]}),
        json!({"messages": [{"role": "tool", "content": "héllo 😀 ".repeat(120)}]}),
    ];
    let mut compress_results: Vec<Value> = Vec::new();
    for case in &compress_cases {
        let mut body = case.clone();
        match rtk_filters_core::compress_messages(&mut body, true) {
            Some(stats) => compress_results.push(json!({
                "stats": {
                    "bytesBefore": stats.bytes_before,
                    "bytesAfter": stats.bytes_after,
                    "hits": stats.hits.iter().map(|h| json!({
                        "shape": h.shape, "filter": h.filter, "saved": h.saved,
                    })).collect::<Vec<_>>(),
                },
                "log": rtk_filters_core::format_rtk_log(Some(&stats)),
                "body": body,
            })),
            None => compress_results.push(Value::Null),
        }
    }

    if let Some(map) = out.as_object_mut() {
        map.insert(
            "compress".into(),
            json!({ "cases": compress_cases, "results": compress_results }),
        );
    }

    println!("{}", serde_json::to_string(&out).expect("serialise"));
}
