//! Port of `open-sse/utils/awsSigv4.js`.
//!
//! Every caller signs a single POST with a JSON body and no query string, so
//! query canonicalisation is deliberately not implemented — the source refuses
//! such URLs outright and this port refuses them with the same message.

use config_core::aws::{
    AWS_SIGV4_ALGORITHM, AWS_SIGV4_DATE_HEADER, AWS_SIGV4_KEY_PREFIX,
    AWS_SIGV4_SECURITY_TOKEN_HEADER, AWS_SIGV4_TERMINATOR,
};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

type HmacSha256 = Hmac<Sha256>;

pub struct Credentials<'a> {
    pub access_key_id: &'a str,
    pub secret_access_key: &'a str,
    pub session_token: Option<&'a str>,
}

pub struct SignRequest<'a> {
    pub method: &'a str,
    /// Absolute URL; its path must already be escaped once.
    pub url: &'a str,
    pub headers: &'a BTreeMap<String, String>,
    pub body: &'a str,
    pub region: &'a str,
    pub service: &'a str,
    pub credentials: Credentials<'a>,
    /// False only for S3-style services.
    pub double_encode_path: bool,
    /// `20150830T123600Z` and `20150830`; the caller formats them from its clock.
    pub amz_date: &'a str,
    pub date_stamp: &'a str,
}

/// `escapeUri` — percent-encode per RFC 3986, leaving only the unreserved set
/// alone. `encodeURIComponent` is not enough: it leaves `!'()*` unescaped, which
/// AWS escapes.
pub fn escape_uri(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.as_bytes() {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(*b as char);
        } else {
            out.push('%');
            out.push_str(&format!("{:02X}", b));
        }
    }
    out
}

fn sha256_hex(payload: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(payload.as_bytes());
    hex::encode(hasher.finalize())
}

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// Canonical URI; each path segment is escaped a second time for services other
/// than S3, which is what a Bedrock model id with `:` requires.
fn canonical_path(pathname: &str, double_encode_path: bool) -> String {
    let path = if pathname.is_empty() { "/" } else { pathname };
    if !double_encode_path {
        return path.to_string();
    }
    let segments: Vec<String> = path.split('/').map(escape_uri).collect();
    let joined = segments.join("/");
    if joined.is_empty() {
        "/".to_string()
    } else {
        joined
    }
}

/// Lowercase names, trim values, collapse internal whitespace runs, sort by name.
fn canonicalize_headers(headers: &BTreeMap<String, String>) -> (String, String) {
    let mut entries: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| {
            let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
            (name.to_lowercase(), collapsed)
        })
        .collect();
    // Plain byte-wise ordering, as the JS `sort(([a],[b]) => a < b ? -1 : ...)`.
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let canonical = entries
        .iter()
        .map(|(n, v)| format!("{n}:{v}\n"))
        .collect::<String>();
    let signed = entries
        .iter()
        .map(|(n, _)| n.clone())
        .collect::<Vec<_>>()
        .join(";");
    (canonical, signed)
}

/// The intermediate strings of a signing operation. Returned so a crosscheck can
/// compare each stage, not only the final signature.
#[derive(Debug)]
pub struct SigningTrace {
    pub canonical_request: String,
    pub string_to_sign: String,
    pub payload_hash: String,
    pub signed_headers: String,
    pub credential_scope: String,
    pub signing_key_hex: String,
    pub signature: String,
}

#[derive(Debug)]
pub struct SignedRequest {
    /// The headers that go on the wire, including `host`, `x-amz-date`, the
    /// optional session token and `Authorization`.
    pub headers: BTreeMap<String, String>,
    pub trace: SigningTrace,
}

/// Split an absolute URL into `host` and path. Rejects a query string, like the
/// source (`new URL(...)` + an explicit `search` guard).
fn split_url(url: &str) -> Result<(String, String, bool), String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or_else(|| format!("unparseable URL {url:?}"))?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err(format!("unparseable URL {url:?}"));
    }
    if let Some(q) = path.find('?') {
        return Err(format!(
            "AWS SigV4 signing does not support query strings (got {}). \
             Move the parameters into the request body, or add proper query canonicalisation first.",
            serde_json::to_string(&path[q..]).unwrap_or_default()
        ));
    }
    let default_port = url.starts_with("https://") && !authority.contains(':');
    let _ = default_port;
    Ok((authority.to_string(), path.to_string(), false))
}

/// `signAwsRequest` with the intermediates exposed.
/// `20150830T123600Z` and `20150830` from a millisecond clock — the two stamps
/// `signAwsRequest` takes, formatted UTC.
pub fn amz_dates(now_ms: i64) -> (String, String) {
    let secs = now_ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = js_date_core::civil_from_days(days);
    let (hour, minute, second) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let stamp = format!("{year:04}{month:02}{day:02}");
    (format!("{stamp}T{hour:02}{minute:02}{second:02}Z"), stamp)
}

pub fn sign_aws_request(req: &SignRequest) -> Result<SignedRequest, String> {
    if req.credentials.access_key_id.is_empty() || req.credentials.secret_access_key.is_empty() {
        return Err("AWS SigV4 requires both accessKeyId and secretAccessKey".into());
    }
    let (host, pathname, _) = split_url(req.url)?;

    let payload_hash = sha256_hex(req.body);

    let mut to_sign: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in req.headers {
        to_sign.insert(k.clone(), v.clone());
    }
    to_sign.insert("host".into(), host);
    to_sign.insert(AWS_SIGV4_DATE_HEADER.into(), req.amz_date.into());
    if let Some(token) = req.credentials.session_token {
        to_sign.insert(AWS_SIGV4_SECURITY_TOKEN_HEADER.into(), token.into());
    }

    let (canonical_headers, signed_headers) = canonicalize_headers(&to_sign);
    let canonical_request = [
        req.method.to_uppercase(),
        canonical_path(&pathname, req.double_encode_path),
        // Always empty: the guard above rejects any URL carrying a query string.
        String::new(),
        canonical_headers,
        signed_headers.clone(),
        payload_hash.clone(),
    ]
    .join("\n");

    let credential_scope = format!(
        "{}/{}/{}/{}",
        req.date_stamp, req.region, req.service, AWS_SIGV4_TERMINATOR
    );
    let string_to_sign = [
        AWS_SIGV4_ALGORITHM.to_string(),
        req.amz_date.to_string(),
        credential_scope.clone(),
        sha256_hex(&canonical_request),
    ]
    .join("\n");

    let mut key = format!(
        "{AWS_SIGV4_KEY_PREFIX}{}",
        req.credentials.secret_access_key
    )
    .into_bytes();
    for part in [
        req.date_stamp,
        req.region,
        req.service,
        AWS_SIGV4_TERMINATOR,
    ] {
        key = hmac(&key, part);
    }
    let signing_key_hex = hex::encode(&key);
    let signature = hex::encode(hmac(&key, &string_to_sign));

    let authorization = format!(
        "{AWS_SIGV4_ALGORITHM} Credential={access_key}/{scope}, SignedHeaders={signed}, Signature={sig}",
        access_key = req.credentials.access_key_id,
        scope = credential_scope,
        signed = signed_headers,
        sig = signature,
    );
    let mut headers = to_sign;
    headers.insert("Authorization".into(), authorization);

    Ok(SignedRequest {
        headers,
        trace: SigningTrace {
            canonical_request,
            string_to_sign,
            payload_hash,
            signed_headers,
            credential_scope,
            signing_key_hex,
            signature,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";

    fn creds() -> Credentials<'static> {
        Credentials {
            access_key_id: "AKIDEXAMPLE",
            secret_access_key: SECRET,
            session_token: None,
        }
    }

    fn iam_headers() -> BTreeMap<String, String> {
        let mut h = BTreeMap::new();
        h.insert(
            "Content-Type".into(),
            "application/x-www-form-urlencoded; charset=utf-8".into(),
        );
        h.insert("Content-Length".into(), "35".into());
        h
    }

    #[test]
    fn escape_uri_matches_js() {
        assert_eq!(escape_uri("a!b'c(d)e*f"), "a%21b%27c%28d%29e%2Af");
        assert_eq!(
            escape_uri("us.anthropic.claude-sonnet-4-20250514-v1:0"),
            "us.anthropic.claude-sonnet-4-20250514-v1%3A0"
        );
        assert_eq!(escape_uri("a b/c~d_e-f.g*"), "a%20b%2Fc~d_e-f.g%2A");
    }

    #[test]
    fn iam_matches_aws4_reference() {
        let body = "Action=ListUsers&Version=2010-05-08";
        let headers = iam_headers();
        let signed = sign_aws_request(&SignRequest {
            method: "POST",
            url: "https://iam.amazonaws.com/",
            headers: &headers,
            body,
            region: "us-east-1",
            service: "iam",
            credentials: creds(),
            double_encode_path: true,
            amz_date: "20150830T123600Z",
            date_stamp: "20150830",
        })
        .unwrap();
        assert_eq!(
            signed.headers["Authorization"],
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/iam/aws4_request, \
             SignedHeaders=content-length;content-type;host;x-amz-date, \
             Signature=afcae41d2eaf39c1b479fff3b5ae64d6806f975e7b6efb60038301a42c8dcb14"
        );
        assert_eq!(signed.headers["x-amz-date"], "20150830T123600Z");
    }

    #[test]
    fn bedrock_versioned_path_matches_aws4_reference() {
        let body = "{\"anthropic_version\":\"bedrock-2023-05-31\",\"messages\":[]}";
        let mut headers = BTreeMap::new();
        headers.insert("Content-Type".into(), "application/json".into());
        let url = "https://bedrock-runtime.us-east-1.amazonaws.com/model/\
                   us.anthropic.claude-sonnet-4-20250514-v1%3A0/invoke-with-response-stream";
        let signed = sign_aws_request(&SignRequest {
            method: "POST",
            url,
            headers: &headers,
            body,
            region: "us-east-1",
            service: "bedrock",
            credentials: creds(),
            double_encode_path: true,
            amz_date: "20150830T123600Z",
            date_stamp: "20150830",
        })
        .unwrap();
        assert_eq!(
            signed.headers["Authorization"],
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/bedrock/aws4_request, \
             SignedHeaders=content-type;host;x-amz-date, \
             Signature=53d28679a943780f541a376e6ae08bb2b10379169a756a881a166d63132c94ab"
        );
    }

    #[test]
    fn session_token_is_sent_and_signed() {
        let mut headers = BTreeMap::new();
        headers.insert("Content-Type".into(), "application/json".into());
        let body = "{\"anthropic_version\":\"bedrock-2023-05-31\",\"messages\":[]}";
        let url = "https://bedrock-runtime.us-east-1.amazonaws.com/model/\
                   us.anthropic.claude-sonnet-4-20250514-v1%3A0/invoke-with-response-stream";
        let signed = sign_aws_request(&SignRequest {
            method: "POST",
            url,
            headers: &headers,
            body,
            region: "us-east-1",
            service: "bedrock",
            credentials: Credentials {
                access_key_id: "AKIDEXAMPLE",
                secret_access_key: SECRET,
                session_token: Some("FwoGZXIvYXdzEExample"),
            },
            double_encode_path: true,
            amz_date: "20150830T123600Z",
            date_stamp: "20150830",
        })
        .unwrap();
        assert_eq!(
            signed.headers["x-amz-security-token"],
            "FwoGZXIvYXdzEExample"
        );
        assert!(signed.headers["Authorization"]
            .contains("SignedHeaders=content-type;host;x-amz-date;x-amz-security-token"));
    }

    #[test]
    fn double_encode_switch_changes_the_signature() {
        let body = "{\"anthropic_version\":\"bedrock-2023-05-31\",\"messages\":[]}";
        let mut headers = BTreeMap::new();
        headers.insert("Content-Type".into(), "application/json".into());
        let url = "https://bedrock-runtime.us-east-1.amazonaws.com/model/\
                   us.anthropic.claude-sonnet-4-20250514-v1%3A0/invoke-with-response-stream";
        let make = |double| {
            sign_aws_request(&SignRequest {
                method: "POST",
                url,
                headers: &headers,
                body,
                region: "us-east-1",
                service: "bedrock",
                credentials: creds(),
                double_encode_path: double,
                amz_date: "20150830T123600Z",
                date_stamp: "20150830",
            })
            .unwrap()
            .headers["Authorization"]
                .clone()
        };
        assert_ne!(make(true), make(false));
    }

    #[test]
    fn refuses_missing_credentials() {
        let headers = BTreeMap::new();
        let err = sign_aws_request(&SignRequest {
            method: "POST",
            url: "https://iam.amazonaws.com/",
            headers: &headers,
            body: "",
            region: "us-east-1",
            service: "iam",
            credentials: Credentials {
                access_key_id: "AKIA",
                secret_access_key: "",
                session_token: None,
            },
            double_encode_path: true,
            amz_date: "20150830T123600Z",
            date_stamp: "20150830",
        })
        .unwrap_err();
        assert!(err.contains("accessKeyId and secretAccessKey"), "{err}");
    }

    #[test]
    fn refuses_query_strings() {
        let headers = BTreeMap::new();
        let err = sign_aws_request(&SignRequest {
            method: "POST",
            url: "https://bedrock-runtime.us-east-1.amazonaws.com/model/x/invoke?b=2&a=a%20b",
            headers: &headers,
            body: "",
            region: "us-east-1",
            service: "bedrock",
            credentials: creds(),
            double_encode_path: true,
            amz_date: "20150830T123600Z",
            date_stamp: "20150830",
        })
        .unwrap_err();
        assert!(err.contains("does not support query strings"), "{err}");
    }
}
