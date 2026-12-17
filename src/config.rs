//! Configuration loading for `suyori-plugin-metadata-anilist`.

use std::env;
use std::time::Duration;

use suyori_plugin_sdk::{SecretString, read_secret_file};
use thiserror::Error;
use url::Url;

/// Default AniList GraphQL endpoint URL.
pub const DEFAULT_GRAPHQL_URL: &str = "https://graphql.anilist.co";
/// Default outbound HTTP timeout in milliseconds.
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;

/// Environment variable overriding the AniList GraphQL endpoint URL.
pub const ENV_ANILIST_GRAPHQL_URL: &str = "ANILIST_GRAPHQL_URL";
/// Environment variable pointing to an optional `file://` AniList bearer token.
pub const ENV_ANILIST_ACCESS_TOKEN_FILE: &str = "ANILIST_ACCESS_TOKEN_FILE";
/// Environment variable overriding the outbound HTTP timeout in milliseconds.
pub const ENV_ANILIST_TIMEOUT_MS: &str = "ANILIST_TIMEOUT_MS";

/// Errors raised while loading or validating [`AniListMetadataConfig`].
#[derive(Debug, Error)]
pub enum AniListMetadataConfigError {
    /// Configured URL is invalid or uses an unsupported scheme.
    #[error("invalid URL for `{field}`: {reason}")]
    InvalidUrl {
        /// Field name.
        field: &'static str,
        /// Safe diagnostic description.
        reason: String,
    },

    /// Failed to read a secret file via `suyori_plugin_sdk::read_secret_file`.
    #[error("secret load failure for `{field}`: {source}")]
    SecretRead {
        /// Field name.
        field: &'static str,
        /// Underlying SDK error (redacted).
        #[source]
        source: suyori_plugin_sdk::SdkError,
    },

    /// Integer environment variable could not be parsed.
    #[error("invalid integer for `{field}`: {reason}")]
    InvalidInteger {
        /// Field name.
        field: &'static str,
        /// Parse error description.
        reason: String,
    },
}

/// Runtime configuration for `suyori-plugin-metadata-anilist`.
#[derive(Debug, Clone)]
pub struct AniListMetadataConfig {
    /// AniList GraphQL endpoint URL.
    pub graphql_url: String,
    /// Optional bearer token loaded from a `file://` secret file.
    pub access_token: Option<SecretString>,
    /// Outbound HTTP request timeout.
    pub request_timeout: Duration,
}

impl Default for AniListMetadataConfig {
    fn default() -> Self {
        Self {
            graphql_url: DEFAULT_GRAPHQL_URL.to_owned(),
            access_token: None,
            request_timeout: Duration::from_millis(DEFAULT_TIMEOUT_MS),
        }
    }
}

impl AniListMetadataConfig {
    /// Override the GraphQL endpoint URL (useful for tests or mirrors).
    pub fn with_graphql_url(mut self, url: impl Into<String>) -> Self {
        self.graphql_url = url.into();
        self
    }

    /// Load an optional AniList bearer token from a `file://` URI or local path.
    pub fn with_access_token_file(
        mut self,
        uri_or_path: &str,
    ) -> Result<Self, AniListMetadataConfigError> {
        let token = read_secret_file(uri_or_path).map_err(|source| {
            AniListMetadataConfigError::SecretRead {
                field: ENV_ANILIST_ACCESS_TOKEN_FILE,
                source,
            }
        })?;
        self.access_token = Some(token);
        Ok(self)
    }

    /// Load configuration from process environment variables and `file://` secret paths.
    pub fn from_env() -> Result<Self, AniListMetadataConfigError> {
        let mut cfg = Self::default();

        if let Some(url) = non_empty_env(ENV_ANILIST_GRAPHQL_URL) {
            cfg.graphql_url = url;
        }
        if let Some(token_path) = non_empty_env(ENV_ANILIST_ACCESS_TOKEN_FILE) {
            cfg = cfg.with_access_token_file(&token_path)?;
        }
        if let Some(raw_timeout) = non_empty_env(ENV_ANILIST_TIMEOUT_MS) {
            let ms: u64 =
                raw_timeout
                    .parse()
                    .map_err(|err| AniListMetadataConfigError::InvalidInteger {
                        field: ENV_ANILIST_TIMEOUT_MS,
                        reason: format!("{err}"),
                    })?;
            if ms == 0 {
                return Err(AniListMetadataConfigError::InvalidInteger {
                    field: ENV_ANILIST_TIMEOUT_MS,
                    reason: "must be greater than zero".into(),
                });
            }
            cfg.request_timeout = Duration::from_millis(ms);
        }

        cfg.validate_url()?;
        Ok(cfg)
    }

    /// Validate that `graphql_url` is a valid HTTP or HTTPS URL with a host.
    pub fn validate_url(&self) -> Result<Url, AniListMetadataConfigError> {
        let parsed = Url::parse(&self.graphql_url).map_err(|err| {
            AniListMetadataConfigError::InvalidUrl {
                field: ENV_ANILIST_GRAPHQL_URL,
                reason: err.to_string(),
            }
        })?;
        match parsed.scheme() {
            "http" | "https" => {}
            other => {
                return Err(AniListMetadataConfigError::InvalidUrl {
                    field: ENV_ANILIST_GRAPHQL_URL,
                    reason: format!("unsupported scheme `{other}`"),
                });
            }
        }
        if parsed.host_str().is_none() {
            return Err(AniListMetadataConfigError::InvalidUrl {
                field: ENV_ANILIST_GRAPHQL_URL,
                reason: "URL must contain a host".into(),
            });
        }
        Ok(parsed)
    }

    /// Extract the egress host hint for the plugin manifest.
    pub fn egress_host_hint(&self) -> Option<String> {
        Url::parse(&self.graphql_url)
            .ok()
            .and_then(|u| u.host_str().map(ToOwned::to_owned))
    }
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}
