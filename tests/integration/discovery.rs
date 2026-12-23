//! Catalog and recommendation coverage with its own upstream and rate budget.
use super::*;

#[tokio::test]
async fn catalog_filters_and_recommendations_preserve_anime_domain() {
    let (graphql_url, state, handle) = spawn_mock_anilist().await;
    let config = AniListMetadataConfig::default().with_graphql_url(graphql_url);

    let router = build_router(config);
    let svc = ConnectRpcService::new(router);
    let base_uri: Uri = "http://localhost".parse().expect("valid synthetic URI");
    let client_cfg = ClientConfig::new(base_uri).with_protocol(Protocol::Connect);

    let cat_client =
        CatalogPluginServiceClient::new(ServiceTransport::new(svc.clone()), client_cfg.clone());
    let rec_client = RecommendationPluginServiceClient::new(ServiceTransport::new(svc), client_cfg);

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
    assert_eq!(rec_caps.supported_seed_id_providers, vec!["anilist"]);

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

    handle.abort();
}
