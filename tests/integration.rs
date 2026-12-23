//! Integration tests for `suyori-plugin-metadata-anilist` against loopback mock AniList servers.

#[path = "integration/discovery.rs"]
mod discovery;
mod support;
use std::time::{SystemTime, UNIX_EPOCH};
use support::spawn_mock_anilist;

use http::Uri;
use serde_json::Value;
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::connectrpc::client::{ClientConfig, ServiceTransport};
use suyori_contracts::connectrpc::{ConnectRpcService, ErrorCode, Protocol};
use suyori_contracts::suyori::common::v1::{
    AnimeFormat, ExternalId, MediaDomain, PageRequest, RelationType, ReleaseStatus, WatchStatus,
};
use suyori_contracts::suyori::plugin::v1::{
    BatchGetMediaMetadataRequest, CatalogPluginServiceClient, FetchCatalogRequest,
    GetEpisodesMetadataRequest, GetManifestRequest, GetMediaMetadataRequest,
    GetMetadataCapabilitiesRequest, GetRateLimitStatusRequest,
    GetRecommendationCapabilitiesRequest, GetRecommendationsRequest, ListCatalogDefinitionsRequest,
    MetadataPluginServiceClient, PluginCategory, PluginServiceClient,
    RecommendationPluginServiceClient, RecommendationSeed, SearchMediaMetadataRequest,
};
use suyori_plugin_metadata_anilist::{
    AniListMetadataConfig, CATALOG_SEASONAL_POPULAR, CATALOG_TOP_RATED, CATALOG_TRENDING_ANIME,
    build_axum_router, build_router,
};
use suyori_plugin_sdk::bind_axum;
use suyori_plugin_sdk::conformance::{assert_plugin_conformance, assert_plugin_conformance_tcp};
#[tokio::test]
async fn plugin_conformance_passes_in_memory_and_over_axum_tcp() {
    let (graphql_url, _state, handle) = spawn_mock_anilist().await;
    let config = AniListMetadataConfig::default().with_graphql_url(graphql_url);

    assert_plugin_conformance(build_router(config.clone()))
        .await
        .expect("in-memory plugin conformance must pass");

    let bound = bind_axum(
        "127.0.0.1:0".parse().expect("loopback addr"),
        build_axum_router(config),
    )
    .await
    .expect("bind axum plugin server");
    let addr = bound.local_addr();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let srv_handle = tokio::spawn(async move {
        let _ = bound
            .serve_until(async move {
                let _ = rx.await;
            })
            .await;
    });

    assert_plugin_conformance_tcp(addr)
        .await
        .expect("axum TCP conformance must pass");

    let healthz = reqwest::get(format!("http://{addr}/healthz"))
        .await
        .expect("GET /healthz");
    assert_eq!(healthz.status(), reqwest::StatusCode::OK);
    let body: Value = healthz.json().await.expect("healthz json");
    assert_eq!(body["state"], "healthy");

    let _ = tx.send(());
    let _ = srv_handle.await;
    handle.abort();
}

#[tokio::test]
async fn metadata_preserves_anime_domain_and_relations() {
    let (graphql_url, state, handle) = spawn_mock_anilist().await;
    let config = AniListMetadataConfig::default().with_graphql_url(graphql_url);

    let router = build_router(config);
    let svc = ConnectRpcService::new(router);
    let base_uri: Uri = "http://localhost".parse().expect("valid synthetic URI");
    let client_cfg = ClientConfig::new(base_uri).with_protocol(Protocol::Connect);

    let plugin_client =
        PluginServiceClient::new(ServiceTransport::new(svc.clone()), client_cfg.clone());
    let meta_client =
        MetadataPluginServiceClient::new(ServiceTransport::new(svc.clone()), client_cfg.clone());
    // 1. Verify manifest declares all 3 categories + ANIME domain
    let manifest = plugin_client
        .get_manifest(GetManifestRequest::default())
        .await
        .expect("get manifest")
        .into_view()
        .to_owned_message()
        .manifest
        .into_option()
        .expect("manifest present");
    assert_eq!(manifest.id, "metadata_anilist");
    assert_eq!(manifest.license_spdx, "AGPL-3.0-or-later");
    assert_eq!(
        manifest.categories,
        vec![
            EnumValue::from(PluginCategory::PLUGIN_CATEGORY_METADATA),
            EnumValue::from(PluginCategory::PLUGIN_CATEGORY_CATALOG),
            EnumValue::from(PluginCategory::PLUGIN_CATEGORY_RECOMMENDATION),
        ]
    );
    assert_eq!(
        manifest.supported_domains,
        vec![EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME)]
    );

    // 2. Metadata capabilities
    let meta_caps = meta_client
        .get_metadata_capabilities(GetMetadataCapabilitiesRequest::default())
        .await
        .expect("meta capabilities")
        .into_view()
        .to_owned_message()
        .capabilities
        .into_option()
        .expect("meta capabilities present");
    assert!(meta_caps.supports_relations && meta_caps.supports_episodes);
    assert_eq!(meta_caps.native_id_provider, "anilist");

    // 3. GetMediaMetadata: Anime Movie MUST remain MEDIA_DOMAIN_ANIME + ANIME_FORMAT_MOVIE
    let movie = meta_client
        .get_media_metadata(GetMediaMetadataRequest {
            external_id: MessageField::some(ExternalId {
                provider: "anilist".into(),
                domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                value: "1001".into(),
                confidence: 1.0,
                source_plugin_id: "metadata_anilist".into(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .expect("get media metadata")
        .into_view()
        .to_owned_message()
        .metadata
        .into_option()
        .expect("metadata present");

    assert_eq!(
        movie.domain,
        EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME)
    );
    assert_eq!(
        movie.anime_format,
        EnumValue::from(AnimeFormat::ANIME_FORMAT_MOVIE)
    );
    assert_eq!(
        movie.release_status,
        EnumValue::from(ReleaseStatus::RELEASE_STATUS_FINISHED)
    );
    assert_eq!(movie.titles.len(), 3);
    assert_eq!(movie.runtime_seconds, Some(115 * 60));
    assert_eq!(movie.tags, vec!["Time Travel".to_owned()]);
    assert_eq!(movie.studios, vec!["Studio Alpha".to_owned()]);
    assert_eq!(movie.relations.len(), 8);
    assert!(movie.relations.iter().any(|r| {
        r.relation_type == EnumValue::from(RelationType::RELATION_TYPE_PREQUEL)
            && r.target_external_id
                .as_option()
                .is_some_and(|id| id.value == "1000")
    }));

    // 4. BatchGetMediaMetadata & GetEpisodesMetadata (short + paginated >50 episodes)
    let batch = meta_client
        .batch_get_media_metadata(BatchGetMediaMetadataRequest {
            external_ids: vec![
                ExternalId {
                    provider: "anilist".into(),
                    domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                    value: "1000".into(),
                    ..Default::default()
                },
                ExternalId {
                    provider: "anilist".into(),
                    domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                    value: "1001".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .await
        .expect("batch metadata")
        .into_view()
        .to_owned_message();
    assert_eq!(batch.items.len(), 2);

    let long_eps = meta_client
        .get_episodes_metadata(GetEpisodesMetadataRequest {
            external_id: MessageField::some(ExternalId {
                provider: "anilist".into(),
                domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                value: "2000".into(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .expect("paginated episodes")
        .into_view()
        .to_owned_message();
    assert_eq!(long_eps.episodes.len(), 72);
    assert_eq!(
        long_eps.episodes[0]
            .episode_ref
            .as_option()
            .expect("ep1 ref")
            .episode_number,
        Some(1)
    );
    assert!(
        long_eps.episodes[0]
            .episode_ref
            .as_option()
            .expect("ep1 ref")
            .external_ids
            .iter()
            .any(|e| e.provider == "anilist"
                && e.value == "2000:1"
                && e.globally_unique_episode_id)
    );
    assert_eq!(long_eps.episodes[0].titles.len(), 1);
    assert_eq!(
        long_eps.episodes[71]
            .episode_ref
            .as_option()
            .expect("ep72 ref")
            .episode_number,
        Some(72)
    );
    assert!(long_eps.episodes[71].aired_at.is_set());
    assert_eq!(*state.episode_pages.lock().await, vec![(1, 50), (2, 50)]);

    // 5. SearchMediaMetadata
    let search = meta_client
        .search_media_metadata(SearchMediaMetadataRequest {
            domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
            query: "Chronicle".into(),
            release_year: Some(2023),
            page: MessageField::some(PageRequest {
                page_size: 10,
                page_token: "1".into(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .expect("search media")
        .into_view()
        .to_owned_message();
    assert_eq!(search.items.len(), 2);
    let search_page = search.page.into_option().expect("page response");
    assert_eq!(search_page.next_page_token, "2");
    assert_eq!(search_page.total_size, Some(42));

    // Reject non-anime domain search
    let bad_domain = meta_client
        .search_media_metadata(SearchMediaMetadataRequest {
            domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE),
            query: "Chronicle".into(),
            ..Default::default()
        })
        .await;
    assert!(bad_domain.is_err());

    // 8. Live X-RateLimit-* reporting
    let limits = plugin_client
        .get_rate_limit_status(GetRateLimitStatusRequest::default())
        .await
        .expect("rate limits")
        .into_view()
        .to_owned_message();
    assert_eq!(limits.buckets.len(), 1);
    assert_eq!(limits.buckets[0].limit, 90);
    assert_eq!(limits.buckets[0].remaining, 81);

    handle.abort();
}

#[tokio::test]
async fn retry_after_only_429_updates_rate_limit_bucket_without_x_ratelimit_limit() {
    let (graphql_url, state, handle) = spawn_mock_anilist().await;
    *state.force_429_retry_after.lock().await = Some(35);

    let config = AniListMetadataConfig::default().with_graphql_url(graphql_url);
    let svc = ConnectRpcService::new(build_router(config));
    let base_uri: Uri = "http://localhost".parse().expect("valid URI");
    let client_cfg = ClientConfig::new(base_uri).with_protocol(Protocol::Connect);
    let meta_client =
        MetadataPluginServiceClient::new(ServiceTransport::new(svc.clone()), client_cfg.clone());
    let plugin_client = PluginServiceClient::new(ServiceTransport::new(svc), client_cfg);

    let before = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_secs() as i64;

    let err = meta_client
        .get_media_metadata(GetMediaMetadataRequest {
            external_id: MessageField::some(ExternalId {
                provider: "anilist".into(),
                domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                value: "1001".into(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .expect_err("429 must fail with ResourceExhausted");
    assert_eq!(err.code, ErrorCode::ResourceExhausted);

    let limits = plugin_client
        .get_rate_limit_status(GetRateLimitStatusRequest::default())
        .await
        .expect("rate limit status")
        .into_view()
        .to_owned_message();
    assert_eq!(limits.buckets.len(), 1);
    assert_eq!(limits.buckets[0].bucket_name, "anilist_graphql");
    assert_eq!(limits.buckets[0].limit, 0);
    assert_eq!(limits.buckets[0].remaining, 0);
    let reset_secs = limits.buckets[0]
        .reset_at
        .as_option()
        .expect("reset_at populated from Retry-After")
        .seconds;
    assert!(
        reset_secs >= before + 34 && reset_secs <= before + 45,
        "unexpected reset_secs={reset_secs} vs before={before}"
    );

    handle.abort();
}
