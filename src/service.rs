//! ConnectRPC `PluginLifecycle`, `MetadataPluginService`, `CatalogPluginService`,
//! and `RecommendationPluginService` implementations for AniList.

use std::collections::HashMap;
use std::sync::Arc;

use suyori_contracts::CONTRACT_VERSION;
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::buffa_types::google::protobuf::Struct;
use suyori_contracts::connectrpc::{
    ConnectError, Encodable, RequestContext, Response, ServiceRequest, ServiceResult,
};
use suyori_contracts::suyori::common::v1::{MediaDomain, PageRequest, PageResponse};
use suyori_contracts::suyori::plugin::v1::{
    BatchGetMediaMetadataRequest, BatchGetMediaMetadataResponse, CatalogDescriptor,
    CatalogPluginService, FetchCatalogRequest, FetchCatalogResponse, GetEpisodesMetadataRequest,
    GetEpisodesMetadataResponse, GetMediaMetadataRequest, GetMediaMetadataResponse,
    GetMetadataCapabilitiesRequest, GetMetadataCapabilitiesResponse,
    GetRecommendationCapabilitiesRequest, GetRecommendationCapabilitiesResponse,
    GetRecommendationsRequest, GetRecommendationsResponse, ListCatalogDefinitionsRequest,
    ListCatalogDefinitionsResponse, MetadataCapabilities, MetadataPluginService, PluginCategory,
    PluginManifest, RateLimitBucket, RecommendationCapabilities, RecommendationPluginService,
    SearchMediaMetadataRequest, SearchMediaMetadataResponse,
};
use suyori_plugin_sdk::{ConfigValidation, HealthReport, ManifestBuilder, PluginLifecycle};
use tokio::sync::RwLock;

use crate::anilist::{
    self, ANILIST_PROVIDER, AniListError, GraphQlContext, MAL_PROVIDER, MAX_BATCH_SIZE,
    RateLimitSnapshot,
};
use crate::config::AniListMetadataConfig;

/// Plugin manifest identifier registered with Suyori Core.
pub const PLUGIN_ID: &str = "metadata_anilist";
/// Human-readable display name.
pub const PLUGIN_NAME: &str = "AniList Metadata, Catalog & Recommendations";
/// SPDX license identifier matching the repository `LICENSE`.
pub const PLUGIN_LICENSE_SPDX: &str = "AGPL-3.0-or-later";

/// Catalog ID for trending Anime on AniList.
pub const CATALOG_TRENDING_ANIME: &str = "anilist_trending_anime";
/// Catalog ID for current season popular Anime on AniList.
pub const CATALOG_SEASONAL_POPULAR: &str = "anilist_seasonal_popular";
/// Catalog ID for highest-rated Anime on AniList.
pub const CATALOG_TOP_RATED: &str = "anilist_top_rated";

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

    fn http_client(&self) -> Result<&reqwest::Client, ConnectError> {
        self.inner
            .http
            .as_ref()
            .map_err(|msg| ConnectError::internal(msg.clone()))
    }

    fn access_token(&self) -> Option<&str> {
        self.inner.config.access_token.as_ref().map(|s| s.expose())
    }
}

impl PluginLifecycle for AniListMetadataPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.inner.manifest
    }

    async fn health_check(&self) -> HealthReport {
        let Ok(client) = self.http_client() else {
            return HealthReport::unhealthy("HTTP client initialization failed");
        };

        match anilist::ping_graphql(
            client,
            &self.inner.config.graphql_url,
            self.access_token(),
            &self.inner.rate_limit,
        )
        .await
        {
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

impl MetadataPluginService for AniListMetadataPlugin {
    async fn get_metadata_capabilities<'a>(
        &'a self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, GetMetadataCapabilitiesRequest>,
    ) -> ServiceResult<impl Encodable<GetMetadataCapabilitiesResponse> + Send + use<'a>> {
        let capabilities = MetadataCapabilities {
            supported_domains: vec![EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME)],
            supported_id_providers: vec![ANILIST_PROVIDER.to_owned(), MAL_PROVIDER.to_owned()],
            supports_episodes: true,
            supports_relations: true,
            supports_artwork: true,
            supports_search: true,
            max_batch_size: MAX_BATCH_SIZE,
            ..Default::default()
        };

        Ok(Response::new(GetMetadataCapabilitiesResponse {
            capabilities: MessageField::some(capabilities),
            ..Default::default()
        }))
    }

    async fn get_media_metadata<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, GetMediaMetadataRequest>,
    ) -> ServiceResult<impl Encodable<GetMediaMetadataResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        let ext_id = req
            .external_id
            .into_option()
            .ok_or_else(|| ConnectError::invalid_argument("external_id is required"))?;
        ensure_anime_domain(ext_id.domain)?;

        let client = self.http_client()?;
        let metadata = anilist::fetch_single_media(
            client,
            &self.inner.config.graphql_url,
            self.access_token(),
            &ext_id,
            &self.inner.rate_limit,
        )
        .await
        .map_err(map_anilist_error)?;

        Ok(Response::new(GetMediaMetadataResponse {
            metadata: MessageField::some(metadata),
            ..Default::default()
        }))
    }

    async fn batch_get_media_metadata<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, BatchGetMediaMetadataRequest>,
    ) -> ServiceResult<impl Encodable<BatchGetMediaMetadataResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        for ext in &req.external_ids {
            ensure_anime_domain(ext.domain)?;
        }

        let client = self.http_client()?;
        let items = anilist::fetch_batch_media(
            client,
            &self.inner.config.graphql_url,
            self.access_token(),
            &req.external_ids,
            &self.inner.rate_limit,
        )
        .await
        .map_err(map_anilist_error)?;

        Ok(Response::new(BatchGetMediaMetadataResponse {
            items,
            ..Default::default()
        }))
    }

    async fn get_episodes_metadata<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, GetEpisodesMetadataRequest>,
    ) -> ServiceResult<impl Encodable<GetEpisodesMetadataResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        let ext_id = req
            .external_id
            .into_option()
            .ok_or_else(|| ConnectError::invalid_argument("external_id is required"))?;
        ensure_anime_domain(ext_id.domain)?;

        let client = self.http_client()?;
        let episodes = anilist::fetch_episodes_metadata(
            client,
            &self.inner.config.graphql_url,
            self.access_token(),
            &ext_id,
            &self.inner.rate_limit,
        )
        .await
        .map_err(map_anilist_error)?;

        Ok(Response::new(GetEpisodesMetadataResponse {
            episodes,
            ..Default::default()
        }))
    }

    async fn search_media_metadata<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, SearchMediaMetadataRequest>,
    ) -> ServiceResult<impl Encodable<SearchMediaMetadataResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        ensure_anime_domain(req.domain)?;

        let (page_num, per_page) = parse_anilist_page(req.page.as_option())?;
        let gql_ctx = GraphQlContext {
            client: self.http_client()?,
            graphql_url: &self.inner.config.graphql_url,
            access_token: self.access_token(),
            rate_limit: &self.inner.rate_limit,
        };
        let (items, page_meta) =
            anilist::search_media(&gql_ctx, &req.query, req.release_year, page_num, per_page)
                .await
                .map_err(map_anilist_error)?;

        Ok(Response::new(SearchMediaMetadataResponse {
            items,
            page: MessageField::some(PageResponse {
                next_page_token: page_meta.next_page_token,
                total_size: page_meta.total_size,
                ..Default::default()
            }),
            ..Default::default()
        }))
    }
}

impl CatalogPluginService for AniListMetadataPlugin {
    async fn list_catalog_definitions<'a>(
        &'a self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, ListCatalogDefinitionsRequest>,
    ) -> ServiceResult<impl Encodable<ListCatalogDefinitionsResponse> + Send + use<'a>> {
        let catalogs = vec![
            CatalogDescriptor {
                catalog_id: CATALOG_TRENDING_ANIME.to_owned(),
                title: "Trending Anime".to_owned(),
                domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                filter_keys: vec![
                    "is_adult".to_owned(),
                    "genre".to_owned(),
                    "format".to_owned(),
                ],
                recommended_ttl_seconds: 1800,
                ..Default::default()
            },
            CatalogDescriptor {
                catalog_id: CATALOG_SEASONAL_POPULAR.to_owned(),
                title: "Seasonal Popular Anime".to_owned(),
                domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                filter_keys: vec![
                    "season".to_owned(),
                    "season_year".to_owned(),
                    "is_adult".to_owned(),
                    "genre".to_owned(),
                    "format".to_owned(),
                ],
                recommended_ttl_seconds: 3600,
                ..Default::default()
            },
            CatalogDescriptor {
                catalog_id: CATALOG_TOP_RATED.to_owned(),
                title: "Top Rated Anime".to_owned(),
                domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                filter_keys: vec![
                    "is_adult".to_owned(),
                    "genre".to_owned(),
                    "format".to_owned(),
                ],
                recommended_ttl_seconds: 21600,
                ..Default::default()
            },
        ];

        Ok(Response::new(ListCatalogDefinitionsResponse {
            catalogs,
            ..Default::default()
        }))
    }

    async fn fetch_catalog<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, FetchCatalogRequest>,
    ) -> ServiceResult<impl Encodable<FetchCatalogResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        let (page_num, per_page) = parse_anilist_page(req.page.as_option())?;
        let filters: HashMap<String, String> = req.filters.into_iter().collect();

        let gql_ctx = GraphQlContext {
            client: self.http_client()?,
            graphql_url: &self.inner.config.graphql_url,
            access_token: self.access_token(),
            rate_limit: &self.inner.rate_limit,
        };
        let (entries, page_meta) =
            anilist::fetch_catalog(&gql_ctx, &req.catalog_id, &filters, page_num, per_page)
                .await
                .map_err(map_anilist_error)?;

        Ok(Response::new(FetchCatalogResponse {
            entries,
            page: MessageField::some(PageResponse {
                next_page_token: page_meta.next_page_token,
                total_size: page_meta.total_size,
                ..Default::default()
            }),
            ..Default::default()
        }))
    }
}

impl RecommendationPluginService for AniListMetadataPlugin {
    async fn get_recommendation_capabilities<'a>(
        &'a self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, GetRecommendationCapabilitiesRequest>,
    ) -> ServiceResult<impl Encodable<GetRecommendationCapabilitiesResponse> + Send + use<'a>> {
        let capabilities = RecommendationCapabilities {
            supported_domains: vec![EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME)],
            supports_seed_media: true,
            supports_profile_history: true,
            ..Default::default()
        };

        Ok(Response::new(GetRecommendationCapabilitiesResponse {
            capabilities: MessageField::some(capabilities),
            ..Default::default()
        }))
    }

    async fn get_recommendations<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, GetRecommendationsRequest>,
    ) -> ServiceResult<impl Encodable<GetRecommendationsResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        ensure_anime_domain(req.domain)?;

        let (offset, limit) = parse_offset_page(req.page.as_option())?;
        let client = self.http_client()?;
        let (recommendations, page_meta) = anilist::fetch_recommendations(
            client,
            &self.inner.config.graphql_url,
            self.access_token(),
            &req.seeds,
            offset,
            limit,
            &self.inner.rate_limit,
        )
        .await
        .map_err(map_anilist_error)?;

        Ok(Response::new(GetRecommendationsResponse {
            recommendations,
            page: MessageField::some(PageResponse {
                next_page_token: page_meta.next_page_token,
                total_size: page_meta.total_size,
                ..Default::default()
            }),
            ..Default::default()
        }))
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

fn ensure_anime_domain(domain: EnumValue<MediaDomain>) -> Result<(), ConnectError> {
    match domain {
        EnumValue::Known(
            MediaDomain::MEDIA_DOMAIN_ANIME | MediaDomain::MEDIA_DOMAIN_UNSPECIFIED,
        ) => Ok(()),
        _ => Err(ConnectError::invalid_argument(
            "metadata_anilist only supports MEDIA_DOMAIN_ANIME",
        )),
    }
}

fn parse_anilist_page(page: Option<&PageRequest>) -> Result<(u32, u32), ConnectError> {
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

fn parse_offset_page(page: Option<&PageRequest>) -> Result<(usize, usize), ConnectError> {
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

fn map_anilist_error(err: AniListError) -> ConnectError {
    match err {
        AniListError::InvalidArgument(msg) => ConnectError::invalid_argument(msg),
        AniListError::NotFound(msg) => ConnectError::not_found(msg),
        AniListError::RateLimited(msg) => ConnectError::resource_exhausted(msg),
        AniListError::Upstream(msg) => ConnectError::unavailable(msg),
    }
}
