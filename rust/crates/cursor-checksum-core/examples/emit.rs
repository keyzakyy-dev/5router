//! JSON harness for `tests/compat/cursor-checksum-crosscheck.mjs`.
//!
//!   cargo run -q -p cursor-checksum-core --example emit
//!   cargo run -q -p cursor-checksum-core --example emit -- checksum <now_ms> <machine_id>
//!   cargo run -q -p cursor-checksum-core --example emit -- session <token>
//!   cargo run -q -p cursor-checksum-core --example emit -- hash <input> <salt>
//!
//! With no arguments it prints every case's result. The subcommands answer one
//! case, so the crosscheck can probe values its own case list does not hold.
//! Arguments are passed through `env::args` verbatim — an empty string is a real
//! empty string, not "missing".

use cursor_checksum_core::{generate_cursor_checksum, generate_hashed64_hex, generate_session_id};
use serde_json::{json, Value};

const CLOCKS: [i64; 6] = [
    0,
    1,
    1_000_000,
    1_700_000_000_000,
    1_099_511_627_776,
    281_474_976_710_656,
];

const MACHINE_IDS: [&str; 4] = ["", "a-b_c", "ñ🙂日", "abcdef"];

const TOKENS: [&str; 7] = ["", "plain", "a::b", "a::b::c", "::x", "x::", "::"];

fn usage() -> ! {
    eprintln!(
        "usage: emit [checksum <now_ms> <machine_id> | session <token> | hash <input> <salt>]"
    );
    std::process::exit(64)
}

fn one(args: &[String]) -> Value {
    match args.first().map(String::as_str) {
        Some("checksum") if args.len() == 3 => {
            let now_ms: i64 = args[1].parse().expect("now_ms must be an integer");
            json!(generate_cursor_checksum(&args[2], now_ms))
        }
        Some("session") if args.len() == 2 => json!(generate_session_id(&args[1])),
        Some("hash") if args.len() == 3 => json!(generate_hashed64_hex(&args[1], &args[2])),
        _ => usage(),
    }
}

fn all() -> Value {
    let checksums: Vec<Value> = CLOCKS
        .iter()
        .flat_map(|now_ms| {
            MACHINE_IDS.iter().map(move |machine_id| {
                json!({
                    "nowMs": now_ms,
                    "machineId": machine_id,
                    "result": generate_cursor_checksum(machine_id, *now_ms),
                })
            })
        })
        .collect();

    let sessions: Vec<Value> = TOKENS
        .iter()
        .map(|token| json!({ "token": token, "result": generate_session_id(token) }))
        .collect();

    let hashes: Vec<Value> = ["", "x", "tok", "ñ🙂日"]
        .iter()
        .flat_map(|input| {
            ["", "machineId"].iter().map(move |salt| {
                json!({
                    "input": input,
                    "salt": salt,
                    "result": generate_hashed64_hex(input, salt),
                })
            })
        })
        .collect();

    json!({ "checksums": checksums, "sessions": sessions, "hashes": hashes })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = if args.is_empty() { all() } else { one(&args) };
    println!("{}", serde_json::to_string(&out).expect("serialise"));
}
