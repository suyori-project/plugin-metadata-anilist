//! Integration tests for `suyori-plugin-metadata-anilist` against loopback mock AniList servers.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::routing::post;
use axum::{Json, Router as AxumRouter};
use http::Uri;
use serde_json::{Value, json};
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
use tokio::net::TcpListener;
use tokio::sync::Mutex;

#[derive(Clone, Default)]
struct MockState {
    episode_pages: Arc<Mutex<Vec<(u64, u64)>>>,
    catalog_vars: Arc<Mutex<Vec<Value>>>,
    recommendation_seed_batches: Arc<Mutex<Vec<Vec<i64>>>>,
    force_429_retry_after: Arc<Mutex<Option<u64>>>,
}

async fn spawn_mock_anilist() -> (String, MockState, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback mock AniList");
    let addr = listener.local_addr().expect("read local addr");
    let graphql_url = format!("http://{addr}/graphql");

    let state = MockState::default();
    let app = AxumRouter::new()
        .route("/graphql", post(mock_graphql))
        .with_state(state.clone());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    (graphql_url, state, handle)
}

fn anime_movie_fixture() -> Value {
    json!({
        "id": 1001,
        "idMal": 2001,
        "format": "MOVIE",
        "status": "FINISHED",
        "title": {
            "english": "The Theatrical Chronicle",
            "romaji": "Gekijouban Chronicle",
            "native": "劇場版クロニクル"
        },
        "description": "A theatrical anime film continuing the main TV arc.",
        "seasonYear": 2024,
        "startDate": { "year": 2024, "month": 7, "day": 12 },
        "endDate": { "year": 2024, "month": 7, "day": 12 },
        "episodes": 1,
        "duration": 115,
        "genres": ["Action", "Sci-Fi"],
        "tags": [
            { "name": "Time Travel", "isMediaSpoiler": false },
            { "name": "Final Twist", "isMediaSpoiler": true }
        ],
        "studios": {
            "nodes": [
                { "name": "Studio Alpha", "isAnimationStudio": true },
                { "name": "Publisher Corp", "isAnimationStudio": false }
            ]
        },
        "averageScore": 88.0,
        "coverImage": {
            "extraLarge": "https://s4.anilist.co/file/poster-1001.jpg",
            "large": "https://s4.anilist.co/file/poster-1001-lg.jpg",
            "medium": "https://s4.anilist.co/file/poster-1001-md.jpg"
        },
        "bannerImage": "https://s4.anilist.co/file/banner-1001.jpg",
        "isAdult": false,
        "relations": {
            "edges": [
                { "relationType": "PREQUEL", "node": { "id": 1000, "type": "ANIME" } },
                { "relationType": "SEQUEL", "node": { "id": 1002, "type": "ANIME" } },
                { "relationType": "SIDE_STORY", "node": { "id": 1003, "type": "ANIME" } },
                { "relationType": "SPIN_OFF", "node": { "id": 1004, "type": "ANIME" } },
                { "relationType": "ADAPTATION", "node": { "id": 3001, "type": "MANGA" } },
                { "relationType": "PARENT", "node": { "id": 999, "type": "ANIME" } },
                { "relationType": "SUMMARY", "node": { "id": 1005, "type": "ANIME" } },
                { "relationType": "ALTERNATIVE", "node": { "id": 1006, "type": "ANIME" } }
            ]
        }
    })
}

fn anime_tv_fixture() -> Value {
    json!({
        "id": 1000,
        "idMal": 2000,
        "format": "TV",
        "status": "RELEASING",
        "title": {
            "english": "Chronicle Series",
            "romaji": "Chronicle TV",
            "native": "クロニクル"
        },
        "description": "Original TV anime series.",
        "seasonYear": 2023,
        "startDate": { "year": 2023, "month": 10, "day": 1 },
        "endDate": null,
        "episodes": 24,
        "duration": 24,
        "genres": ["Action", "Drama"],
        "tags": [{ "name": "Ensemble Cast", "isMediaSpoiler": false }],
        "studios": { "nodes": [{ "name": "Studio Alpha", "isAnimationStudio": true }] },
        "averageScore": 84.0,
        "coverImage": { "extraLarge": "https://s4.anilist.co/file/poster-1000.jpg" },
        "bannerImage": null,
        "isAdult": false,
        "relations": {
            "edges": [
                { "relationType": "SEQUEL", "node": { "id": 1001, "type": "ANIME" } }
            ]
        }
    })
}

async fn mock_graphql(
    State(state): State<MockState>,
    Json(body): Json<Value>,
) -> (StatusCode, HeaderMap, Json<Value>) {
    if let Some(retry_after) = *state.force_429_retry_after.lock().await {
        let mut resp_headers = HeaderMap::new();
        resp_headers.insert(
            "retry-after",
            HeaderValue::from_str(&retry_after.to_string()).expect("valid retry-after"),
        );
        return (
            StatusCode::TOO_MANY_REQUESTS,
            resp_headers,
            Json(json!({ "errors": [{ "message": "Too Many Requests.", "status": 429 }] })),
        );
    }

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert("x-ratelimit-limit", HeaderValue::from_static("90"));
    resp_headers.insert("x-ratelimit-remaining", HeaderValue::from_static("81"));
    resp_headers.insert("x-ratelimit-reset", HeaderValue::from_static("1800000120"));

    let query = body
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let variables = body.get("variables").cloned().unwrap_or_else(|| json!({}));

    if query.contains("__typename") {
        return (
            StatusCode::OK,
            resp_headers,
            Json(json!({ "data": { "__typename": "Query" } })),
        );
    }

    if query.contains("GetAnimeMedia") {
        let id = variables.get("id").and_then(Value::as_i64);
        let media = match id {
            Some(1001) => anime_movie_fixture(),
            Some(1000) => anime_tv_fixture(),
            _ => {
                return (
                    StatusCode::NOT_FOUND,
                    resp_headers,
                    Json(json!({ "errors": [{ "message": "Not Found", "status": 404 }] })),
                );
            }
        };
        return (
            StatusCode::OK,
            resp_headers,
            Json(json!({ "data": { "Media": media } })),
        );
    }

    if query.contains("BatchAnimeById") {
        return (
            StatusCode::OK,
            resp_headers,
            Json(json!({
                "data": {
                    "Page": {
                        "media": [anime_tv_fixture(), anime_movie_fixture()]
                    }
                }
            })),
        );
    }

    if query.contains("AnimeEpisodes") {
        let media_id = variables.get("id").and_then(Value::as_i64).unwrap_or(1000);
        let page = variables.get("page").and_then(Value::as_u64).unwrap_or(1);
        let per_page = variables
            .get("perPage")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        state.episode_pages.lock().await.push((page, per_page));

        if media_id == 2000 {
            let (start, end, has_next) = match page {
                1 => (1_u64, 50_u64, true),
                2 => (51_u64, 72_u64, false),
                _ => (0, 0, false),
            };
            let nodes: Vec<Value> = if start > 0 {
                (start..=end)
                    .map(|ep| {
                        json!({
                            "episode": ep,
                            "airingAt": 1_700_000_000 + (ep as i64) * 604_800
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            };
            return (
                StatusCode::OK,
                resp_headers,
                Json(json!({
                    "data": {
                        "Media": {
                            "id": 2000,
                            "episodes": 72,
                            "duration": 24,
                            "airingSchedule": {
                                "pageInfo": {
                                    "currentPage": page,
                                    "hasNextPage": has_next
                                },
                                "nodes": nodes
                            },
                            "streamingEpisodes": [
                                {
                                    "title": "Episode 1 - Opening Arc",
                                    "thumbnail": "https://img.example.invalid/long-ep1.jpg"
                                }
                            ]
                        }
                    }
                })),
            );
        }

        return (
            StatusCode::OK,
            resp_headers,
            Json(json!({
                "data": {
                    "Media": {
                        "id": 1000,
                        "episodes": 2,
                        "duration": 24,
                        "airingSchedule": {
                            "pageInfo": { "currentPage": 1, "hasNextPage": false },
                            "nodes": [
                                { "episode": 1, "airingAt": 1696118400 },
                                { "episode": 2, "airingAt": 1696723200 }
                            ]
                        },
                        "streamingEpisodes": [
                            {
                                "title": "Episode 1 - Awakening",
                                "thumbnail": "https://img.example.invalid/ep1.jpg"
                            },
                            {
                                "title": "Episode 2 - Departure",
                                "thumbnail": "https://img.example.invalid/ep2.jpg"
                            }
                        ]
                    }
                }
            })),
        );
    }

    if query.contains("SearchAnime") {
        return (
            StatusCode::OK,
            resp_headers,
            Json(json!({
                "data": {
                    "Page": {
                        "pageInfo": {
                            "currentPage": 1,
                            "hasNextPage": true,
                            "total": 42
                        },
                        "media": [anime_tv_fixture(), anime_movie_fixture()]
                    }
                }
            })),
        );
    }

    if query.contains("FetchAnimeCatalog") {
        state.catalog_vars.lock().await.push(variables.clone());
        let sort_first = variables["sort"][0].as_str().unwrap_or_default();
        let media = match sort_first {
            "TRENDING_DESC" => json!([
                { "id": 154587, "averageScore": 91.0 },
                { "id": 1001, "averageScore": 88.0 }
            ]),
            "SCORE_DESC" => json!([
                { "id": 5114, "averageScore": 90.0 },
                { "id": 154587, "averageScore": 91.0 }
            ]),
            _ => json!([
                { "id": 1000, "averageScore": 84.0 }
            ]),
        };
        return (
            StatusCode::OK,
            resp_headers,
            Json(json!({
                "data": {
                    "Page": {
                        "pageInfo": {
                            "currentPage": 1,
                            "hasNextPage": false,
                            "total": 2
                        },
                        "media": media
                    }
                }
            })),
        );
    }

    if query.contains("SeededRecommendations") {
        let requested_ids: Vec<i64> = variables
            .get("ids")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default();
        state
            .recommendation_seed_batches
            .lock()
            .await
            .push(requested_ids.clone());

        let mut media_nodes = Vec::new();
        if requested_ids.contains(&1000) {
            media_nodes.push(json!({
                "id": 1000,
                "title": { "english": "Chronicle Series", "romaji": "Chronicle TV" },
                "recommendations": {
                    "nodes": [
                        {
                            "rating": 25,
                            "mediaRecommendation": { "id": 1001, "type": "ANIME", "averageScore": 88.0 }
                        },
                        {
                            "rating": 40,
                            "mediaRecommendation": { "id": 7777, "type": "ANIME", "averageScore": 86.0 }
                        },
                        {
                            "rating": -15,
                            "mediaRecommendation": { "id": 9991, "type": "ANIME", "averageScore": 45.0 }
                        },
                        {
                            "rating": 0,
                            "mediaRecommendation": { "id": 9992, "type": "ANIME", "averageScore": 60.0 }
                        },
                        {
                            "rating": 30,
                            "mediaRecommendation": { "id": 1002, "type": "ANIME", "averageScore": 72.0 }
                        },
                        {
                            "rating": 99,
                            "mediaRecommendation": { "id": 8888, "type": "MANGA", "averageScore": 92.0 }
                        }
                    ]
                }
            }));
        }
        if requested_ids.contains(&1001) {
            media_nodes.push(json!({
                "id": 1001,
                "title": { "english": "The Theatrical Chronicle", "romaji": "Gekijouban Chronicle" },
                "recommendations": {
                    "nodes": [
                        {
                            "rating": 15,
                            "mediaRecommendation": { "id": 7777, "type": "ANIME", "averageScore": 86.0 }
                        },
                        {
                            "rating": 10,
                            "mediaRecommendation": { "id": 6666, "type": "ANIME", "averageScore": 82.0 }
                        }
                    ]
                }
            }));
        }
        if requested_ids.contains(&1002) {
            media_nodes.push(json!({
                "id": 1002,
                "title": { "english": "Dropped Show", "romaji": "Dropped Show" },
                "recommendations": {
                    "nodes": [
                        {
                            "rating": 100,
                            "mediaRecommendation": { "id": 9999, "type": "ANIME", "averageScore": 70.0 }
                        }
                    ]
                }
            }));
        }

        return (
            StatusCode::OK,
            resp_headers,
            Json(json!({
                "data": {
                    "Page": {
                        "media": media_nodes
                    }
                }
            })),
        );
    }

    (
        StatusCode::BAD_REQUEST,
        resp_headers,
        Json(json!({ "errors": [{ "message": "Unhandled mock GraphQL query" }] })),
    )
}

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
async fn metadata_catalog_and_recommendations_preserve_anime_domain_and_relations() {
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
    let cat_client =
        CatalogPluginServiceClient::new(ServiceTransport::new(svc.clone()), client_cfg.clone());
    let rec_client = RecommendationPluginServiceClient::new(ServiceTransport::new(svc), client_cfg);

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
        1
    );
    assert_eq!(long_eps.episodes[0].titles.len(), 1);
    assert_eq!(
        long_eps.episodes[71]
            .episode_ref
            .as_option()
            .expect("ep72 ref")
            .episode_number,
        72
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

    // 6. CatalogPluginService: ListCatalogDefinitions + FetchCatalog + season_year-only bugfix
    let defs = cat_client
        .list_catalog_definitions(ListCatalogDefinitionsRequest::default())
        .await
        .expect("list catalog definitions")
        .into_view()
        .to_owned_message();
    let catalog_ids: Vec<&str> = defs
        .catalogs
        .iter()
        .map(|c| c.catalog_id.as_str())
        .collect();
    assert_eq!(
        catalog_ids,
        vec![
            CATALOG_TRENDING_ANIME,
            CATALOG_SEASONAL_POPULAR,
            CATALOG_TOP_RATED
        ]
    );

    // season_year WITHOUT season must NOT inject current calendar season
    let year_only = cat_client
        .fetch_catalog(FetchCatalogRequest {
            catalog_id: CATALOG_SEASONAL_POPULAR.into(),
            filters: [("season_year".to_owned(), "2024".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        })
        .await
        .expect("fetch year-only catalog")
        .into_view()
        .to_owned_message();
    assert!(!year_only.entries.is_empty());

    let top_rated_year_only = cat_client
        .fetch_catalog(FetchCatalogRequest {
            catalog_id: CATALOG_TOP_RATED.into(),
            filters: [("season_year".to_owned(), "2022".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        })
        .await
        .expect("fetch top rated year-only catalog")
        .into_view()
        .to_owned_message();
    assert!(!top_rated_year_only.entries.is_empty());

    // Default seasonal catalog with no filters injects both current season & seasonYear
    let _default_seasonal = cat_client
        .fetch_catalog(FetchCatalogRequest {
            catalog_id: CATALOG_SEASONAL_POPULAR.into(),
            ..Default::default()
        })
        .await
        .expect("fetch default seasonal catalog");

    let recorded_catalog_vars = state.catalog_vars.lock().await;
    assert_eq!(recorded_catalog_vars.len(), 3);
    assert_eq!(recorded_catalog_vars[0]["seasonYear"], 2024);
    assert!(
        recorded_catalog_vars[0].get("season").is_none(),
        "season must be omitted when only season_year is supplied: {:?}",
        recorded_catalog_vars[0]
    );
    assert_eq!(recorded_catalog_vars[1]["seasonYear"], 2022);
    assert!(
        recorded_catalog_vars[1].get("season").is_none(),
        "season must be omitted on top_rated when only season_year is supplied: {:?}",
        recorded_catalog_vars[1]
    );
    assert!(recorded_catalog_vars[2].get("season").is_some());
    assert!(recorded_catalog_vars[2].get("seasonYear").is_some());
    drop(recorded_catalog_vars);

    // 7. RecommendationPluginService: exclude negative/zero ratings and DROPPED seeds
    let rec_caps = rec_client
        .get_recommendation_capabilities(GetRecommendationCapabilitiesRequest::default())
        .await
        .expect("rec capabilities")
        .into_view()
        .to_owned_message()
        .capabilities
        .into_option()
        .expect("rec capabilities present");
    assert!(rec_caps.supports_seed_media && rec_caps.supports_profile_history);

    let recs = rec_client
        .get_recommendations(GetRecommendationsRequest {
            domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
            seeds: vec![
                RecommendationSeed {
                    external_id: MessageField::some(ExternalId {
                        provider: "anilist".into(),
                        domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                        value: "1000".into(),
                        ..Default::default()
                    }),
                    score_normalized: Some(90),
                    status: EnumValue::from(WatchStatus::WATCH_STATUS_COMPLETED),
                    ..Default::default()
                },
                RecommendationSeed {
                    external_id: MessageField::some(ExternalId {
                        provider: "anilist".into(),
                        domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                        value: "1001".into(),
                        ..Default::default()
                    }),
                    score_normalized: Some(85),
                    status: EnumValue::from(WatchStatus::WATCH_STATUS_COMPLETED),
                    ..Default::default()
                },
                RecommendationSeed {
                    external_id: MessageField::some(ExternalId {
                        provider: "anilist".into(),
                        domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                        value: "1002".into(),
                        ..Default::default()
                    }),
                    score_normalized: Some(80),
                    status: EnumValue::from(WatchStatus::WATCH_STATUS_DROPPED),
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .await
        .expect("get recommendations")
        .into_view()
        .to_owned_message();
    // 1001 was a seed, 1002 was a DROPPED seed (excluded from seeding AND target output),
    // 9991 had rating -15, 9992 had rating 0, 8888 was MANGA -> only 7777 and 6666 remain!
    let rec_ids: Vec<&str> = recs
        .recommendations
        .iter()
        .map(|r| r.external_id.as_option().expect("rec ext").value.as_str())
        .collect();
    assert_eq!(rec_ids, vec!["7777", "6666"]);

    let queried_batches = state.recommendation_seed_batches.lock().await;
    assert_eq!(queried_batches.len(), 1);
    assert!(
        !queried_batches[0].contains(&1002),
        "DROPPED seed 1002 must not be queried as a positive recommendation seed"
    );
    drop(queried_batches);

    // Only-DROPPED seeds return empty recommendations without hitting AniList
    let dropped_only = rec_client
        .get_recommendations(GetRecommendationsRequest {
            domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
            seeds: vec![RecommendationSeed {
                external_id: MessageField::some(ExternalId {
                    provider: "anilist".into(),
                    domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                    value: "1002".into(),
                    ..Default::default()
                }),
                score_normalized: None,
                status: EnumValue::from(WatchStatus::WATCH_STATUS_DROPPED),
                ..Default::default()
            }],
            ..Default::default()
        })
        .await
        .expect("dropped-only recommendations")
        .into_view()
        .to_owned_message();
    assert!(dropped_only.recommendations.is_empty());
    assert_eq!(state.recommendation_seed_batches.lock().await.len(), 1);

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
