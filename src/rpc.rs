//! ConnectRPC `MetadataPluginService`, `CatalogPluginService`, and
//! `RecommendationPluginService` RPC handlers for [`AniListMetadataPlugin`].

use std::collections::HashMap;

use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::connectrpc::{
    ConnectError, Encodable, RequestContext, Response, ServiceRequest, ServiceResult,
};
use suyori_contracts::suyori::common::v1::{MediaDomain, PageResponse};
use suyori_contracts::suyori::plugin::v1::{
    BatchGetMediaMetadataRequest, BatchGetMediaMetadataResponse, CatalogPluginService,
    FetchCatalogRequest, FetchCatalogResponse, GetEpisodesMetadataRequest,
    GetEpisodesMetadataResponse, GetMediaMetadataRequest, GetMediaMetadataResponse,
    GetMetadataCapabilitiesRequest, GetMetadataCapabilitiesResponse,
    GetRecommendationCapabilitiesRequest, GetRecommendationCapabilitiesResponse,
    GetRecommendationsRequest, GetRecommendationsResponse, ListCatalogDefinitionsRequest,
    ListCatalogDefinitionsResponse, MetadataCapabilities, MetadataPluginService,
    RecommendationCapabilities, RecommendationPluginService, SearchMediaMetadataRequest,
    SearchMediaMetadataResponse,
};

use crate::catalog;
use crate::client;
use crate::graphql::{ANILIST_PROVIDER, MAL_PROVIDER, MAX_BATCH_SIZE};
use crate::recommendations;
use crate::service::{
    AniListMetadataPlugin, ensure_anime_domain, map_anilist_error, parse_anilist_page,
    parse_offset_page,
};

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
            native_id_provider: ANILIST_PROVIDER.to_owned(),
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

        let ctx = self.graphql_ctx()?;
        let metadata = client::fetch_single_media(&ctx, &ext_id)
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

        let ctx = self.graphql_ctx()?;
        let items = client::fetch_batch_media(&ctx, &req.external_ids)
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

        let ctx = self.graphql_ctx()?;
        let episodes = client::fetch_episodes_metadata(&ctx, &ext_id)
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
        let ctx = self.graphql_ctx()?;
        let (items, page_meta) =
            client::search_media(&ctx, &req.query, req.release_year, page_num, per_page)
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
        Ok(Response::new(ListCatalogDefinitionsResponse {
            catalogs: catalog::catalog_definitions(),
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

        let ctx = self.graphql_ctx()?;
        let (entries, page_meta) =
            catalog::fetch_catalog(&ctx, &req.catalog_id, &filters, page_num, per_page)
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
            supported_seed_id_providers: vec![ANILIST_PROVIDER.to_owned()],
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
        let ctx = self.graphql_ctx()?;
        let (items, page_meta) =
            recommendations::fetch_recommendations(&ctx, &req.seeds, offset, limit)
                .await
                .map_err(map_anilist_error)?;

        Ok(Response::new(GetRecommendationsResponse {
            recommendations: items,
            page: MessageField::some(PageResponse {
                next_page_token: page_meta.next_page_token,
                total_size: page_meta.total_size,
                ..Default::default()
            }),
            ..Default::default()
        }))
    }
}
