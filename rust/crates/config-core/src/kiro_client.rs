//! Port of `open-sse/config/kiroClient.js`.

pub const KIRO_IDE_VERSION: &str = "1.4.154";
pub const KIRO_SDK_VERSION: &str = "1.0.0";
pub const KIRO_AGENT_OS: &str = "windows";
pub const KIRO_AGENT_OS_VERSION: &str = "10.0.26200";
pub const KIRO_NODE_VERSION: &str = "22.21.1";

/// `KIRO_SDK_CLIENTS` — the IDE names itself per AWS SDK client, so the
/// User-Agent differs between the streaming and runtime APIs.
pub struct KiroSdkClient {
    pub api: &'static str,
    pub metrics: &'static str,
}

pub const KIRO_SDK_STREAMING: KiroSdkClient = KiroSdkClient {
    api: "codewhispererstreaming",
    metrics: "E",
};

pub const KIRO_SDK_RUNTIME: KiroSdkClient = KiroSdkClient {
    api: "codewhispererruntime",
    metrics: "N,E",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_values() {
        assert_eq!(KIRO_IDE_VERSION, "1.4.154");
        assert_eq!(KIRO_AGENT_OS, "windows");
        assert_eq!(KIRO_SDK_STREAMING.api, "codewhispererstreaming");
        assert_eq!(KIRO_SDK_RUNTIME.metrics, "N,E");
    }
}
