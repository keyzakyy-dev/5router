//! Crosscheck probe for `tests/compat/aws-credentials-crosscheck.mjs`.
//!
//! Reads `[{ credentials, env }]` on stdin and prints, per case, the mode, the
//! region verdict, and the static-mode resolution — the same three answers the
//! source's pure half gives.

use std::io::Read;

use aws_core::credentials::{
    detect_credential_mode, resolve_aws_credentials, resolve_region, AwsEnv, CredentialError,
};
use serde_json::{json, Value};

fn env_of(value: &Value) -> AwsEnv {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    AwsEnv {
        aws_region: text("AWS_REGION"),
        aws_default_region: text("AWS_DEFAULT_REGION"),
    }
}

/// `{ ok: value }` or `{ err: message }`, matching the script's capture helper.
fn capture<T>(result: Result<T, CredentialError>) -> Value
where
    T: Into<Value>,
{
    match result {
        Ok(value) => json!({ "ok": value.into() }),
        Err(error) => json!({ "err": error.message() }),
    }
}

fn main() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).expect("stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("json");

    let out: Vec<Value> = cases
        .iter()
        .map(|case| {
            let credentials = case.get("credentials").filter(|v| !v.is_null());
            let env = env_of(case.get("env").unwrap_or(&Value::Null));
            let mode = detect_credential_mode(credentials);
            let region = capture(resolve_region(credentials, &env).map(Value::String));
            // The source's `resolveAwsCredentials` calls `resolveRegion(credentials)`
            // with no env argument (the process env). The injected env is a seam
            // of `resolveRegion` only, so resolution uses the default here.
            let (resolved, profile_refused) =
                match resolve_aws_credentials(credentials, &AwsEnv::default(), 1000) {
                    Ok(r) => (
                        json!({
                            "accessKeyId": r.access_key_id,
                            "secretAccessKey": r.secret_access_key,
                            "sessionToken": r.session_token,
                            "region": r.region,
                            "mode": r.mode.as_str(),
                            "expiresAt": r.expires_at,
                        }),
                        false,
                    ),
                    Err(CredentialError::ProfileUnsupported) => (
                        json!({ "err": CredentialError::ProfileUnsupported.message() }),
                        true,
                    ),
                    Err(error) => (json!({ "err": error.message() }), false),
                };
            json!({
                "mode": mode.as_str(),
                "region": region,
                "resolved": resolved,
                "profileRefused": profile_refused,
            })
        })
        .collect();

    println!("{}", Value::Array(out));
}
