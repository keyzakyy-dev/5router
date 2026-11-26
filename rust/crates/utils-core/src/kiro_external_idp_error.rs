//! The `Error` values `kiroExternalIdp.js` throws, message-for-message.
//!
//! Every message is a literal from the source; the `TypeError` case is the one
//! unreachable-from-a-typed-caller branch (`providerSpecificData` is `null`).

/// One of the source's `throw new Error(...)` sites, or the `TypeError` the
/// source would raise on a `null` `providerSpecificData`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    TokenEndpointRequired,
    TokenEndpointInvalidUrl,
    TokenEndpointNotHttps,
    TokenEndpointNotMicrosoft,
    RefreshTokenRequired,
    ClientIdRequired,
    ScopeRequired,
    /// `Cannot read properties of null (reading 'clientId')` — a `TypeError`,
    /// not an `Error`, so it is kept distinct.
    ProviderSpecificDataNull,
}

impl Error {
    pub fn message(&self) -> &'static str {
        match self {
            Error::TokenEndpointRequired => "token_endpoint is required",
            Error::TokenEndpointInvalidUrl => "token_endpoint must be a valid URL",
            Error::TokenEndpointNotHttps => "token_endpoint must use https",
            Error::TokenEndpointNotMicrosoft => "token_endpoint must be a Microsoft login endpoint",
            Error::RefreshTokenRequired => "refresh token is required",
            Error::ClientIdRequired => "clientId is required for external_idp refresh",
            Error::ScopeRequired => "scope is required for external_idp refresh",
            Error::ProviderSpecificDataNull => {
                "Cannot read properties of null (reading 'clientId')"
            }
        }
    }

    /// True for the source's `TypeError` (a null `providerSpecificData`).
    pub fn is_type_error(&self) -> bool {
        matches!(self, Error::ProviderSpecificDataNull)
    }

    pub(crate) fn required() -> Self {
        Error::TokenEndpointRequired
    }

    pub(crate) fn invalid_url() -> Self {
        Error::TokenEndpointInvalidUrl
    }

    pub(crate) fn not_https() -> Self {
        Error::TokenEndpointNotHttps
    }

    pub(crate) fn not_microsoft() -> Self {
        Error::TokenEndpointNotMicrosoft
    }

    pub(crate) fn refresh_token_required() -> Self {
        Error::RefreshTokenRequired
    }

    pub(crate) fn client_id_required() -> Self {
        Error::ClientIdRequired
    }

    pub(crate) fn scope_required() -> Self {
        Error::ScopeRequired
    }

    pub(crate) fn null_psd() -> Self {
        Error::ProviderSpecificDataNull
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Error {}
