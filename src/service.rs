//! ConnectRPC `PluginLifecycle` state, manifest assembly, and shared service helpers.

use std::sync::Arc;

use suyori_contracts::CONTRACT_VERSION;
use suyori_contracts::buffa::EnumValue;
use suyori_contracts::buffa_types::google::protobuf::Struct;
use suyori_contracts::connectrpc::ConnectError;
use suyori_contracts::suyori::common::v1::{MediaDomain, PageRequest};
use suyori_contracts::suyori::plugin::v1::{PluginCategory, PluginManifest, RateLimitBucket};
use suyori_plugin_sdk::{ConfigValidation, HealthReport, ManifestBuilder, PluginLifecycle};
use tokio::sync::RwLock;

use crate::client;
use crate::config::AniListMetadataConfig;
use crate::graphql::{AniListError, GraphQlContext, MAX_BATCH_SIZE};
use crate::rate_limit::RateLimitSnapshot;

/// Plugin manifest identifier registered with Suyori Core.
pub const PLUGIN_ID: &str = "metadata_anilist";
/// Human-readable display name.
pub const PLUGIN_NAME: &str = "AniList Metadata, Catalog & Recommendations";
/// SPDX license identifier matching the repository `LICENSE`.
pub const PLUGIN_LICENSE_SPDX: &str = "AGPL-3.0-or-later";

/// Suyori Metadata, Catalog, and Recommendation plugin backed by AniList GraphQL.
#[derive(Clone)]
pub struct AniListMetadataPlugin {
    inner: Arc<AniListMetadataInner>,
}

struct AniListMetadataInner {
    manifest: PluginManifest,
    config: AniListMetadataConfig,
    http: Result<reqwest::Client, String>,
    rate_limit: RwLock<Option<RateLimitSnapshot>>,
}

impl AniListMetadataPlugin {
    /// Construct a new [`AniListMetadataPlugin`] from declarative configuration.
    pub fn new(config: AniListMetadataConfig) -> Self {
        let manifest = build_manifest(&config);
        let http = reqwest::Client::builder()
            .timeout(config.request_timeout)
            .user_agent(format!(
                "suyori-plugin-metadata-anilist/{}",
                env!("CARGO_PKG_VERSION")
            ))
            .build()
            .map_err(|err| format!("failed to construct HTTP client: {err}"));

        Self {
            inner: Arc::new(AniListMetadataInner {
                manifest,
                config,
                http,
                rate_limit: RwLock::new(None),
            }),
        }
    }

    pub(crate) fn graphql_ctx(&self) -> Result<GraphQlContext<'_>, ConnectError> {
        let http = self
            .inner
            .http
            .as_ref()
            .map_err(|msg| ConnectError::internal(msg.clone()))?;
        Ok(GraphQlContext {
            client: http,
            graphql_url: &self.inner.config.graphql_url,
            access_token: self.inner.config.access_token.as_ref().map(|s| s.expose()),
            rate_limit: &self.inner.rate_limit,
        })
    }
}

impl PluginLifecycle for AniListMetadataPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.inner.manifest
    }

    async fn health_check(&self) -> HealthReport {
        let Ok(ctx) = self.graphql_ctx() else {
            return HealthReport::unhealthy("HTTP client initialization failed");
        };

        match client::ping_graphql(&ctx).await {
            Ok(()) => HealthReport::healthy("AniList GraphQL API reachable")
                .with_detail("graphql_url", self.inner.config.graphql_url.clone()),
            Err(AniListError::RateLimited(msg)) => HealthReport::degraded(msg),
            Err(err) => HealthReport::unhealthy(format!("AniList GraphQL unreachable: {err}")),
        }
    }

    async fn validate_config(&self, _config: Option<&Struct>) -> ConfigValidation {
        let mut validation = ConfigValidation::ok();
        if let Err(err) = self.inner.config.validate_url() {
            validation = validation.with_error(err.to_string());
        }
        validation
    }

    async fn rate_limits(&self) -> Vec<RateLimitBucket> {
        let guard = self.inner.rate_limit.read().await;
        match guard.as_ref() {
            Some(snapshot) => vec![snapshot.to_proto()],
            None => Vec::new(),
        }
    }
}

fn build_manifest(config: &AniListMetadataConfig) -> PluginManifest {
    let mut builder = ManifestBuilder::new(
        PLUGIN_ID,
        PLUGIN_NAME,
        env!("CARGO_PKG_VERSION"),
        PLUGIN_LICENSE_SPDX,
    )
    .category(PluginCategory::PLUGIN_CATEGORY_METADATA)
    .category(PluginCategory::PLUGIN_CATEGORY_CATALOG)
    .category(PluginCategory::PLUGIN_CATEGORY_RECOMMENDATION)
    .domain(MediaDomain::MEDIA_DOMAIN_ANIME)
    .supports_batching(true);

    if let Some(host) = config.egress_host_hint() {
        builder = builder.egress_host(host);
    }

    builder.build().unwrap_or_else(|_| PluginManifest {
        id: PLUGIN_ID.to_owned(),
        name: PLUGIN_NAME.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        contract_version: CONTRACT_VERSION.to_owned(),
        license_spdx: PLUGIN_LICENSE_SPDX.to_owned(),
        categories: vec![
            EnumValue::from(PluginCategory::PLUGIN_CATEGORY_METADATA),
            EnumValue::from(PluginCategory::PLUGIN_CATEGORY_CATALOG),
            EnumValue::from(PluginCategory::PLUGIN_CATEGORY_RECOMMENDATION),
        ],
        supported_domains: vec![EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME)],
        supports_batching: true,
        ..Default::default()
    })
}

pub(crate) fn ensure_anime_domain(domain: EnumValue<MediaDomain>) -> Result<(), ConnectError> {
    match domain {
        EnumValue::Known(
            MediaDomain::MEDIA_DOMAIN_ANIME | MediaDomain::MEDIA_DOMAIN_UNSPECIFIED,
        ) => Ok(()),
        _ => Err(ConnectError::invalid_argument(
            "metadata_anilist only supports MEDIA_DOMAIN_ANIME",
        )),
    }
}

pub(crate) fn parse_anilist_page(page: Option<&PageRequest>) -> Result<(u32, u32), ConnectError> {
    let Some(req) = page else {
        return Ok((1, 20));
    };
    let page_num = if req.page_token.trim().is_empty() {
        1
    } else {
        let parsed: u32 = req.page_token.trim().parse().map_err(|_| {
            ConnectError::invalid_argument(format!("invalid page_token `{}`", req.page_token))
        })?;
        parsed.max(1)
    };
    let per_page = if req.page_size == 0 {
        20
    } else {
        req.page_size.clamp(1, MAX_BATCH_SIZE)
    };
    Ok((page_num, per_page))
}

pub(crate) fn parse_offset_page(
    page: Option<&PageRequest>,
) -> Result<(usize, usize), ConnectError> {
    let Some(req) = page else {
        return Ok((0, 20));
    };
    let offset = if req.page_token.trim().is_empty() {
        0
    } else {
        req.page_token.trim().parse::<usize>().map_err(|_| {
            ConnectError::invalid_argument(format!("invalid page_token `{}`", req.page_token))
        })?
    };
    let limit = if req.page_size == 0 {
        20
    } else {
        usize::try_from(req.page_size).unwrap_or(20)
    };
    Ok((offset, limit))
}

pub(crate) fn map_anilist_error(err: AniListError) -> ConnectError {
    match err {
        AniListError::InvalidArgument(msg) => ConnectError::invalid_argument(msg),
        AniListError::NotFound(msg) => ConnectError::not_found(msg),
        AniListError::RateLimited(msg) => ConnectError::resource_exhausted(msg),
        AniListError::Upstream(msg) => ConnectError::unavailable(msg),
    }
}
