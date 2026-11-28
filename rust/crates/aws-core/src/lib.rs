//! Port of `open-sse/utils/awsEventStream.js` and `open-sse/utils/awsSigv4.js`.
//!
//! Both are pure: no network, filesystem, timers or global state. AWS protocol
//! constants come from `config-core::aws` rather than being restated here.
//! Crypto uses the workspace's existing `sha2`/`hmac`/`hex`.

pub mod credentials;
pub mod event_stream;
pub mod sigv4;

pub use credentials::{
    bedrock_probe_request, bedrock_probe_verdict, compute_expires_at, detect_credential_mode,
    read_static_credentials, resolve_aws_credentials, resolve_region, AwsCredentials, AwsEnv,
    CredentialError, CredentialMode, ProbeOutcome,
};
pub use event_stream::{
    crc32, encode_event_frame, parse_event_frame, EventFrame, HeaderValue, Limits,
};
pub use sigv4::{
    amz_dates, escape_uri, sign_aws_request, Credentials, SignRequest, SignedRequest, SigningTrace,
};
