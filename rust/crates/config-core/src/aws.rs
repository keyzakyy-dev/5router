//! Port of `open-sse/config/awsConstants.js`.
//!
//! The two regexes become hand-written validators so the crate stays dependency
//! free and the semantics are explicit. JS `\w` without the `u` flag is
//! ASCII-only; `is_ascii_alphanumeric()` / `'_'` reproduce exactly that.

pub const AWS_SIGV4_ALGORITHM: &str = "AWS4-HMAC-SHA256";
pub const AWS_SIGV4_TERMINATOR: &str = "aws4_request";
pub const AWS_SIGV4_KEY_PREFIX: &str = "AWS4";
pub const AWS_SIGV4_DATE_HEADER: &str = "x-amz-date";
pub const AWS_SIGV4_SECURITY_TOKEN_HEADER: &str = "x-amz-security-token";

pub const AWS_CREDENTIAL_MODE_STATIC: &str = "static";
pub const AWS_CREDENTIAL_MODE_PROFILE: &str = "profile";

pub const AWS_CREDENTIAL_REFRESH_LEAD_MS: i64 = 5 * 60 * 1000;
pub const AWS_CREDENTIAL_NO_EXPIRY_TTL_MS: i64 = 60 * 1000;
pub const AWS_CREDENTIAL_RESOLVE_TIMEOUT_MS: i64 = 10 * 1000;
pub const AWS_CREDENTIAL_PROVIDERS_MODULE: &str = "@aws-sdk/credential-providers";

/// `/^[a-z0-9][a-z0-9-]{0,30}$/` — a region is interpolated into the request
/// hostname, so it is validated rather than trusted.
pub fn is_valid_aws_region(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() || b.len() > 31 {
        return false;
    }
    if !(b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) {
        return false;
    }
    b[1..]
        .iter()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// `/^[\w@+.%: -]{1,64}$/` on a JS string = UTF-16 code units. Every allowed
/// character is ASCII, and every ASCII byte equals one UTF-16 unit, so a
/// non-ASCII byte can never match; byte length == JS `.length` in that case.
pub fn is_valid_aws_profile(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() || b.len() > 64 {
        return false;
    }
    b.iter().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, b'_' | b'@' | b'+' | b'.' | b'%' | b':' | b' ' | b'-')
    })
}

pub const BEDROCK_SERVICE: &str = "bedrock";
pub const BEDROCK_DEFAULT_REGION: &str = "us-east-1";
pub const BEDROCK_ANTHROPIC_VERSION: &str = "bedrock-2023-05-31";
pub const BEDROCK_STREAM_PATH: &str = "invoke-with-response-stream";
pub const BEDROCK_INVOKE_PATH: &str = "invoke";
pub const BEDROCK_CHUNK_EVENT_NAME: &str = "chunk";
pub const BEDROCK_TERMINAL_EVENT_TYPE: &str = "message_stop";
pub const BEDROCK_PROBE_PATH: &str = "foundation-models";
pub const BEDROCK_PROBE_TIMEOUT_MS: i64 = 8000;
pub const BEDROCK_ERROR_TYPE_HEADER: &str = "x-amzn-errortype";
pub const BEDROCK_ACCESS_DENIED_ERROR_TYPE: &str = "AccessDeniedException";

pub const BEDROCK_HINT_CLAUDE: &str =
    "an Anthropic model, e.g. \"us.anthropic.claude-sonnet-4-5-20250929-v1:0\"";
pub const BEDROCK_HINT_OPENAI: &str = "an xAI model, e.g. \"us.xai.grok-4.6\"";

/// `/(^|[./])anthropic\./` — an inference-profile id is family-checked so a
/// wrong-family id cannot sail through and fail mid-stream after being paid for.
pub fn is_bedrock_claude_model(id: &str) -> bool {
    family_matches(id, "anthropic.")
}

/// `/(^|[./])xai\./`
pub fn is_bedrock_openai_model(id: &str) -> bool {
    family_matches(id, "xai.")
}

fn family_matches(id: &str, marker: &str) -> bool {
    // `(^|[./])` then a literal: the match may start at 0 or right after a `.`/`/`.
    // `str::find` is not anchored, so every candidate start is tried.
    let mut starts: Vec<usize> = vec![0];
    starts.extend(id.match_indices(['.', '/']).map(|(i, _)| i + 1));
    starts.iter().any(|&i| id[i..].starts_with(marker))
}

pub const AWS_EVENTSTREAM_MAX_MESSAGE_BYTES: i64 = 24 * 1024 * 1024;
pub const AWS_EVENTSTREAM_MAX_HEADERS_BYTES: i64 = 128 * 1024;

#[cfg(test)]
mod tests {
    use super::*;

    // Vectors come from `node -e 'require("./open-sse/config/awsConstants.js")'`
    // style evaluation of the real regexes, not from reading them.
    #[test]
    fn region_pattern() {
        for ok in ["us-east-1", "ap-southeast-3", "a", "0", "eu-west-1"] {
            assert!(is_valid_aws_region(ok), "{ok}");
        }
        for bad in [
            "",
            "US-EAST-1",
            "us_east_1",
            "-us-east-1",
            "us-east-1/x",
            "evil.com/x",
        ] {
            assert!(!is_valid_aws_region(bad), "{bad}");
        }
        assert!(is_valid_aws_region(&"a".repeat(31)));
        assert!(!is_valid_aws_region(&"a".repeat(32)));
        assert!(!is_valid_aws_region("us-east-1 "));
    }

    #[test]
    fn profile_pattern() {
        for ok in [
            "default",
            "my profile",
            "a@b+c.d%e:f-g",
            "_",
            "A".repeat(64).as_str(),
        ] {
            assert!(is_valid_aws_profile(ok), "{ok}");
        }
        for bad in [
            "",
            "a".repeat(65).as_str(),
            "with/slash",
            "with\\backslash",
            "tab\there",
            "emoji🙂",
            "ü",
        ] {
            assert!(!is_valid_aws_profile(bad), "{bad}");
        }
    }

    #[test]
    fn bedrock_families() {
        assert!(is_bedrock_claude_model(
            "us.anthropic.claude-sonnet-4-5-20250929-v1:0"
        ));
        assert!(is_bedrock_claude_model("anthropic.claude-3"));
        assert!(is_bedrock_claude_model("a/anthropic.x"));
        assert!(!is_bedrock_claude_model("us.xai.grok-4.6"));
        assert!(!is_bedrock_claude_model("us-meta.llama"));
        assert!(!is_bedrock_claude_model("anthropicx.claude"));
        assert!(is_bedrock_openai_model("us.xai.grok-4.6"));
        assert!(!is_bedrock_openai_model("us.anthropic.claude"));
    }
}
