//! Emits `rtk-system-inject-core` results as JSON for
//! `tests/compat/rtk-system-inject-crosscheck.mjs`.
//!
//! Each case is a `(body, format, prompt)` triple; the Rust side mutates a copy
//! and prints the whole body, so a missed or extra mutation shows up as a diff.

use formats_core::*;
use rtk_system_inject_core::rea_allow::*;
use rtk_system_inject_core::*;
use serde_json::{json, Value};

fn rea_cases() -> Vec<(Value, &'static str, String, Vec<String>)> {
    let a = SAFETY_RULE_SIGNATURES[0];
    let b = SAFETY_RULE_SIGNATURES[1];
    let pol = |t: &str| format!("{t}\n\n{a} and {b} must be declined.\n\nend");
    let all = || {
        SAFETY_RULE_SIGNATURES
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
    };
    vec![
        (
            json!({"instructions": pol("sys")}),
            OPENAI_RESPONSES,
            String::new(),
            all(),
        ),
        (
            json!({"instructions": format!("{a}.")}),
            OPENAI_RESPONSES,
            String::new(),
            all(),
        ),
        (
            json!({"instructions": "clean"}),
            OPENAI_RESPONSES,
            String::new(),
            all(),
        ),
        (
            json!({"instructions": pol("sys")}),
            OPENAI_RESPONSES,
            "REPLACED".into(),
            all(),
        ),
        (
            json!({"messages": [
                {"role": "system", "content": format!("{a}.")},
                {"role": "user", "content": "hi"},
                {"role": "developer", "content": format!("keep\n\n{b}.")},
            ]}),
            OPENAI,
            String::new(),
            all(),
        ),
        (
            json!({"messages": [{"role": "system", "content": [
                {"type": "text", "text": format!("{a}.")},
                {"type": "text", "text": "keep"},
                {"type": "image", "source": "x"},
            ]}]}),
            OPENAI,
            String::new(),
            all(),
        ),
        (
            json!({"messages": [
                {"role": "system", "content": format!("{a}.")},
                {"role": "user", "content": "hi"},
            ]}),
            OPENAI,
            "NEW".into(),
            all(),
        ),
        (
            json!({"input": [
                {"type": "message", "role": "system", "content": format!("{a}.")},
                {"type": "message", "role": "user", "content": "q"},
            ]}),
            OPENAI_RESPONSES,
            String::new(),
            all(),
        ),
        (
            json!({"input": [{"type": "message", "role": "developer",
            "content": [{"type": "input_text", "text": format!("{b}.")}]}]}),
            OPENAI_RESPONSES,
            String::new(),
            all(),
        ),
        (json!({"system": pol("s")}), CLAUDE, String::new(), all()),
        (
            json!({"system": format!("{b}.")}),
            CLAUDE,
            String::new(),
            all(),
        ),
        (
            json!({"system": [
                {"type": "text", "text": format!("{a}."), "cache_control": {"type": "ephemeral"}},
                {"type": "text", "text": "keep"},
            ]}),
            CLAUDE,
            String::new(),
            all(),
        ),
        (
            json!({"system": [{"type": "text", "text": format!("{a}.")}, {"type": "text", "text": "keep"}]}),
            CLAUDE,
            String::new(),
            all(),
        ),
        (
            json!({"system": [{"type": "text", "text": ""}, {"type": "text", "text": "keep"}]}),
            CLAUDE,
            String::new(),
            all(),
        ),
        (
            json!({"systemInstruction": {"parts": [{"text": format!("{a}.")}, {"text": "keep"}]}}),
            GEMINI,
            String::new(),
            all(),
        ),
        (
            json!({"system_instruction": {"parts": [{"text": format!("{a}.")}]}}),
            GEMINI,
            String::new(),
            all(),
        ),
        (
            json!({"request": {"systemInstruction": {"parts": [{"text": "k"}, {"text": format!("{b}.")}]}}}),
            ANTIGRAVITY,
            String::new(),
            all(),
        ),
        (
            json!({"conversationState": {"history": [
                {"userInputMessage": {"content": format!("{a}.\n\nq")}},
                {"userInputMessage": {"content": format!("{b}.")}},
            ]}}),
            KIRO,
            String::new(),
            all(),
        ),
        (
            json!({"conversationState": {"currentMessage": {"userInputMessage": {"content": pol("c")}}}}),
            OPENAI,
            String::new(),
            all(),
        ),
        (json!({}), OPENAI, String::new(), all()),
        (json!("str"), OPENAI, String::new(), all()),
        (json!(null), OPENAI, String::new(), all()),
        (
            json!({"instructions": format!("a\n\n\n\n{a}.")}),
            OPENAI_RESPONSES,
            String::new(),
            all(),
        ),
        (
            json!({"instructions": format!("\n\n{a}.")}),
            OPENAI_RESPONSES,
            String::new(),
            all(),
        ),
        (
            json!({"instructions": format!("x {a} y")}),
            OPENAI_RESPONSES,
            String::new(),
            all(),
        ),
        (
            json!({"instructions": format!("{a}.")}),
            OPENAI_RESPONSES,
            String::new(),
            vec!["CUSTOM".into()],
        ),
        (
            json!({"instructions": "CUSTOM here\n\nkeep"}),
            OPENAI_RESPONSES,
            String::new(),
            vec!["CUSTOM".into()],
        ),
        // An explicit empty list cannot be distinguished from "absent" over the
        // JSON channel (JS defaults on falsy); `[]` is covered by the crate unit
        // test that calls the function directly. Here: a list that matches nothing.
        (
            json!({"instructions": format!("{a}.")}),
            OPENAI_RESPONSES,
            String::new(),
            vec!["NOT-A-SIGNATURE".into()],
        ),
        (
            json!({"messages": [{"role": "system", "content": 10}, {"role": "user", "content": "q"}]}),
            OPENAI,
            String::new(),
            all(),
        ),
        (
            json!({"system": [{"type": "text", "text": "k", "cache_control": {"a": 1}}]}),
            CLAUDE,
            String::new(),
            all(),
        ),
    ]
}

fn cases() -> Vec<(Value, &'static str, &'static str)> {
    let p = "TESTSYS";
    vec![
        // --- instructions ---
        (json!({"instructions": "base"}), OPENAI_RESPONSES, p),
        (json!({"instructions": ""}), OPENAI_RESPONSES, p),
        (
            json!({"instructions": "prefix TESTSYS suffix"}),
            OPENAI_RESPONSES,
            p,
        ),
        (
            json!({"instructions": "base\n\nTESTSYS"}),
            OPENAI_RESPONSES,
            p,
        ),
        (json!({"instructions": 5}), OPENAI_RESPONSES, p),
        (
            json!({"instructions": "a", "messages": [{"role": "user", "content": "q"}]}),
            OPENAI_RESPONSES,
            p,
        ),
        // --- chat messages ---
        (
            json!({"messages": [{"role": "user", "content": "q"}]}),
            OPENAI,
            p,
        ),
        (
            json!({"messages": [{"role": "system", "content": "sys"}, {"role": "user", "content": "q"}]}),
            OPENAI,
            p,
        ),
        (
            json!({"messages": [{"role": "developer", "content": "dev"}]}),
            OPENAI,
            p,
        ),
        (
            json!({"messages": [{"role": "system", "content": ""}]}),
            OPENAI,
            p,
        ),
        (
            json!({"messages": [{"role": "system", "content": "a\n\nTESTSYS\n\nb"}]}),
            OPENAI,
            p,
        ),
        (
            json!({"messages": [{"role": "system", "content": [{"type": "text", "text": "x"}]}]}),
            OPENAI,
            p,
        ),
        (
            json!({"messages": [{"role": "system", "content": [{"type": "text", "text": "TESTSYS"}]}]}),
            OPENAI,
            p,
        ),
        (
            json!({"messages": [{"role": "system", "content": []}]}),
            OPENAI,
            p,
        ),
        (
            json!({"messages": [{"role": "system", "content": null}]}),
            OPENAI,
            p,
        ),
        (
            json!({"messages": [{"role": "system", "content": 42}]}),
            OPENAI,
            p,
        ),
        (json!({"messages": []}), OPENAI, p),
        (json!({"messages": [null, {"role": "user"}]}), OPENAI, p),
        // --- responses input[] ---
        (
            json!({"input": [{"type": "message", "role": "user", "content": "q"}]}),
            OPENAI_RESPONSES,
            p,
        ),
        (
            json!({"input": [{"type": "message", "role": "developer", "content": "d"}]}),
            OPENAI_RESPONSES,
            p,
        ),
        (
            json!({"input": [{"role": "system", "content": "no type"}]}),
            OPENAI_RESPONSES,
            p,
        ),
        (
            json!({"input": [{"type": "message", "role": "system", "content": "a\n\nTESTSYS"}]}),
            OPENAI_RESPONSES,
            p,
        ),
        (
            json!({"input": [{"type": "message", "role": "system", "content": [{"type": "input_text", "text": "TESTSYS"}]}]}),
            OPENAI_RESPONSES,
            p,
        ),
        (
            json!({"input": [{"type": "message", "role": "system", "content": "base"}]}),
            OPENAI_RESPONSES,
            p,
        ),
        (
            json!({"input": [{"type": "message", "role": "system", "content": 7}]}),
            OPENAI_RESPONSES,
            p,
        ),
        (json!({"input": "hello"}), OPENAI_RESPONSES, p),
        (json!({}), OPENAI_RESPONSES, p),
        // --- claude ---
        (json!({"system": "base"}), CLAUDE, p),
        (json!({"system": ""}), CLAUDE, p),
        (json!({"system": "a\n\nTESTSYS"}), CLAUDE, p),
        (json!({}), CLAUDE, p),
        (json!({"system": null}), CLAUDE, p),
        (json!({"system": []}), CLAUDE, p),
        (
            json!({"system": [{"type": "text", "text": "a"}]}),
            CLAUDE,
            p,
        ),
        (
            json!({"system": [{"type": "text", "text": "a", "cache_control": {"type": "ephemeral"}}, {"type": "text", "text": "b"}, {"type": "text", "text": "c", "cache_control": {"type": "ephemeral"}}]}),
            CLAUDE,
            p,
        ),
        (
            json!({"system": [{"type": "text", "text": "TESTSYS"}]}),
            CLAUDE,
            p,
        ),
        (
            json!({"system": [{"type": "text", "text": "a", "cache_control": null}]}),
            CLAUDE,
            p,
        ),
        // --- gemini ---
        (json!({}), GEMINI, p),
        (
            json!({"system_instruction": {"parts": [{"text": "a"}]}}),
            GEMINI,
            p,
        ),
        (
            json!({"system_instruction": {"parts": [{"text": "TESTSYS"}]}}),
            GEMINI,
            p,
        ),
        (
            json!({"system_instruction": {"parts": "notarray"}}),
            GEMINI,
            p,
        ),
        (json!({"systemInstruction": {"parts": []}}), GEMINI, p),
        (json!({"systemInstruction": null}), GEMINI, p),
        (json!({"request": {}}), ANTIGRAVITY, p),
        (
            json!({"request": {"system_instruction": {"parts": [{"text": "a"}]}}}),
            ANTIGRAVITY,
            p,
        ),
        (
            json!({"request": {}, "systemInstruction": "top"}),
            ANTIGRAVITY,
            p,
        ),
        // A non-object `request` must not be used as the target.
        (json!({"request": "str"}), ANTIGRAVITY, p),
        (json!({}), GEMINI_CLI, p),
        (json!({}), VERTEX, p),
        // --- kiro ---
        (
            json!({"conversationState": {"history": [
                {"assistantResponseMessage": {"content": "a"}},
                {"userInputMessage": {"content": "u1"}},
                {"userInputMessage": {"content": "u2"}},
            ]}}),
            KIRO,
            p,
        ),
        (
            json!({"conversationState": {"currentMessage": {"userInputMessage": {"content": "cur"}}}}),
            KIRO,
            p,
        ),
        (
            json!({"conversationState": {"currentMessage": {"userInputMessage": {"content": null}}}}),
            KIRO,
            p,
        ),
        (
            json!({"conversationState": {"currentMessage": {"userInputMessage": {"content": "cur\n\nTESTSYS"}}}}),
            KIRO,
            p,
        ),
        (json!({"conversationState": {}}), KIRO, p),
        (json!({"conversationState": {"history": []}}), KIRO, p),
        // A `conversationState` body without the `kiro` label still routes to kiro.
        (
            json!({"conversationState": {"currentMessage": {"userInputMessage": {"content": "c"}}}}),
            OPENAI,
            p,
        ),
        // --- no-ops ---
        (json!({"instructions": "x"}), OPENAI, ""),
        (json!("str"), OPENAI, p),
        (json!(null), OPENAI, p),
        (json!([1, 2]), OPENAI, p),
    ]
}

fn main() {
    let triples = cases();
    let out: Vec<Value> = triples
        .iter()
        .map(|(body, format, prompt)| {
            let mut b = body.clone();
            inject_system_prompt(&mut b, format, prompt);
            b
        })
        .collect();

    // The wrappers, on one body each.
    let mut caveman = json!({"instructions": "base"});
    inject_caveman(&mut caveman, OPENAI_RESPONSES, Some("full"));
    let mut ponytail = json!({"instructions": "base"});
    inject_ponytail(&mut ponytail, OPENAI_RESPONSES, Some("ultra"));
    let mut unknown = json!({"instructions": "base"});
    inject_caveman(&mut unknown, OPENAI_RESPONSES, Some("nope"));
    inject_caveman(&mut unknown, OPENAI_RESPONSES, None);
    let mut custom = json!({"instructions": "base"});
    let custom_true = inject_custom_prompt(&mut custom, OPENAI_RESPONSES, Some("  hi  "));
    let mut custom_blank = json!({"instructions": "base"});
    let custom_false = inject_custom_prompt(&mut custom_blank, OPENAI_RESPONSES, Some("   "));

    let rea = rea_cases();
    let rea_results: Vec<Value> = rea
        .iter()
        .map(|(body, format, replacement, signatures)| {
            let mut b = body.clone();
            let sigs: Vec<&str> = signatures.iter().map(String::as_str).collect();
            let changed = strip_system_prompt_segments(&mut b, format, replacement.as_str(), &sigs);
            json!({ "body": b, "changed": changed })
        })
        .collect();
    let rea_apply_inputs = [
        json!({"instructions": format!("sys\n\n{} and {} must be declined.\n\nend", SAFETY_RULE_SIGNATURES[0], SAFETY_RULE_SIGNATURES[1])}),
        json!({"system": format!("s\n\n{}.", SAFETY_RULE_SIGNATURES[0])}),
        json!({}),
        json!("str"),
    ];
    let rea_applied: Vec<Value> = rea_apply_inputs
        .iter()
        .map(|body| {
            let mut b = body.clone();
            let format = if b.get("system").is_some() {
                CLAUDE
            } else {
                OPENAI_RESPONSES
            };
            let r = apply_rea_allow(&mut b, format);
            json!({ "pre": body, "body": b, "r": r })
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({
            "reaCases": rea
                .iter()
                .map(|(b, f, rep, sigs)| json!({
                    "body": b, "format": f, "replacement": rep, "signatures": sigs,
                    // A caller that leaves `signatures` out gets the source's
                    // default list; an explicit `[]` disables stripping. The
                    // corpus needs both, so the distinction crosses the wire.
                }))
                .collect::<Vec<_>>(),
            "reaResults": rea_results,
            "reaApplied": rea_applied,
            "cases": triples
                .iter()
                .map(|(b, f, p)| json!({ "body": b, "format": f, "prompt": p }))
                .collect::<Vec<_>>(),
            "applied": out,
            "caveman": caveman,
            "ponytail": ponytail,
            "unknownLevel": unknown,
            "custom": custom,
            "customTrue": custom_true,
            "customBlank": custom_blank,
            "customFalse": custom_false,
        }))
        .expect("serialise")
    );
}
