// Cross-check CLI for this crate's oracle comparison (the JS suite it drove was removed with the oracle).
// Reads a JSON request on stdin, writes a JSON response on stdout.
use identity::*;
use serde_json::{json, Value};
use std::io::Read;

fn main() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    let req: Value = serde_json::from_str(&input).unwrap();
    let op = req["op"].as_str().unwrap_or("");
    let data_dir = req["dataDir"].as_str().unwrap_or("/tmp");

    let out = match op {
        "parseApiKey" => {
            let secret = req["secret"].as_str().unwrap();
            let key = req["key"].as_str().unwrap();
            match parse_api_key(secret, key) {
                Some(p) => {
                    json!({"ok": true, "machineId": p.machine_id, "keyId": p.key_id, "isNewFormat": p.is_new_format})
                }
                None => json!({"ok": false}),
            }
        }
        "crc8" => {
            let secret = req["secret"].as_str().unwrap();
            let machine = req["machineId"].as_str().unwrap();
            let key_id = req["keyId"].as_str().unwrap();
            json!({"ok": true, "crc": crc8(secret, machine, key_id)})
        }
        "generateKey" => {
            let secret = req["secret"].as_str().unwrap();
            let machine = req["machineId"].as_str().unwrap();
            let g = generate_api_key_with_machine_env_for(secret, machine);
            json!({"ok": true, "key": g.key, "keyId": g.key_id})
        }
        "machineId" => {
            let mut store = MachineIdStore::new(data_dir);
            let salt = req["salt"].as_str();
            json!({"ok": true, "id": store.consistent_machine_id(salt)})
        }
        "jwtSecret" => {
            let v = load_jwt_secret_with(None, data_dir);
            json!({"ok": true, "secret": v})
        }
        "verifyPassword" => {
            let pw = req["password"].as_str().unwrap();
            let hash = req["hash"].as_str().unwrap();
            json!({"ok": true, "valid": verify_hash(pw, hash)})
        }
        "hashPassword" => {
            let pw = req["password"].as_str().unwrap();
            json!({"ok": true, "hash": bcrypt::hash(pw, 10).unwrap()})
        }
        other => json!({"ok": false, "error": format!("unknown op {other}")}),
    };
    println!("{out}");
}
