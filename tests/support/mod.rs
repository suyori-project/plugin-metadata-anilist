//! Loopback GraphQL peer and captured request counters.
mod fixtures;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::routing::post;
use axum::{Json, Router as AxumRouter};
use fixtures::{anime_movie_fixture, anime_tv_fixture};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::Mutex;

#[derive(Clone, Default)]
pub(super) struct MockState {
    pub(super) episode_pages: Arc<Mutex<Vec<(u64, u64)>>>,
    pub(super) catalog_vars: Arc<Mutex<Vec<Value>>>,
    pub(super) recommendation_seed_batches: Arc<Mutex<Vec<Vec<i64>>>>,
    pub(super) force_429_retry_after: Arc<Mutex<Option<u64>>>,
}

pub(super) async fn spawn_mock_anilist() -> (String, MockState, tokio::task::JoinHandle<()>) {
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
