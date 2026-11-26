//! Port of `open-sse/utils/awsEventStream.js` and `open-sse/utils/awsSigv4.js`.
//!
//! Both are pure: no network, filesystem, timers or global state. AWS protocol
//! constants come from `config-core::aws` rather than being restated here.
//! Crypto uses the workspace's existing `sha2`/`hmac`/`hex`.

pub mod event_stream;
pub mod sigv4;

pub use event_stream::{
    crc32, encode_event_frame, parse_event_frame, EventFrame, HeaderValue, Limits,
};
pub use sigv4::{
    escape_uri, sign_aws_request, Credentials, SignRequest, SignedRequest, SigningTrace,
};
