//! AniList GraphQL client and mappers for Anime metadata, catalogs, and recommendations.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::buffa_types::google::protobuf::Timestamp;
use suyori_contracts::suyori::common::v1::{
    AnimeFormat, Artwork, EpisodeKind, EpisodeRef, ExternalId, LocalizedText, MediaDomain,
    RelationType, ReleaseStatus,
};
use suyori_contracts::suyori::plugin::v1::{
    CatalogEntry, EpisodeMetadata, MediaMetadata, MediaRelation, RateLimitBucket,
    RecommendationSeed,
};
use thiserror::Error;
use time::{Date, Month, OffsetDateTime};
use tokio::sync::RwLock;

use crate::service::PLUGIN_ID;

/// Rate-limit bucket identifier reported via `GetRateLimitStatus`.
pub const RATE_LIMIT_BUCKET_NAME: &str = "anilist_graphql";
/// AniList external ID provider namespace.
pub const ANILIST_PROVIDER: &str = "anilist";
/// MyAnimeList external ID provider namespace returned alongside AniList IDs when present.
pub const MAL_PROVIDER: &str = "mal";

/// Maximum batch size for `BatchGetMediaMetadata`.
pub const MAX_BATCH_SIZE: u32 = 50;

/// Live AniList HTTP rate-limit snapshot parsed from `X-RateLimit-*` response headers.
#[derive(Debug, Clone)]
pub struct RateLimitSnapshot {
    /// Quota per window (`X-RateLimit-Limit`).
    pub limit: u32,
    /// Remaining requests in current window (`X-RateLimit-Remaining`).
    pub remaining: u32,
    /// Optional window reset timestamp.
    pub reset_at: Option<Timestamp>,
}

impl RateLimitSnapshot {
    /// Convert to Suyori's Protobuf [`RateLimitBucket`].
    pub fn to_proto(&self) -> RateLimitBucket {
        RateLimitBucket {
            bucket_name: RATE_LIMIT_BUCKET_NAME.to_owned(),
            limit: self.limit,
            remaining: self.remaining,
            reset_at: self
                .reset_at
                .clone()
                .map(MessageField::some)
                .unwrap_or_else(MessageField::none),
            ..Default::default()
        }
    }
}

/// Errors raised while querying AniList GraphQL.
#[derive(Debug, Error)]
pub enum AniListError {
    /// Caller supplied invalid arguments.
    #[error("invalid AniList metadata request: {0}")]
    InvalidArgument(String),

    /// Requested media or catalog was not found.
    #[error("AniList resource not found: {0}")]
    NotFound(String),

    /// Upstream AniList rate limit exceeded (HTTP 429).
    #[error("AniList rate limit exceeded: {0}")]
    RateLimited(String),

    /// Upstream HTTP or GraphQL execution error.
    #[error("AniList upstream error: {0}")]
    Upstream(String),
}

#[derive(Debug, Serialize)]
struct GraphQlRequest<'a> {
    query: &'a str,
    variables: Value,
}

#[derive(Debug, Deserialize)]
struct GraphQlEnvelope<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<GraphQlErrorEntry>,
}

#[derive(Debug, Deserialize)]
struct GraphQlErrorEntry {
    message: String,
    #[serde(default)]
    status: Option<u16>,
}

#[derive(Debug, Clone, Deserialize)]
struct FuzzyDate {
    year: Option<i32>,
    month: Option<u8>,
    day: Option<u8>,
}

#[derive(Debug, Clone, Deserialize)]
struct TitleNode {
    #[serde(default)]
    english: Option<String>,
    #[serde(default)]
    romaji: Option<String>,
    #[serde(default)]
    native: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CoverImageNode {
    #[serde(default)]
    extra_large: Option<String>,
    #[serde(default)]
    large: Option<String>,
    #[serde(default)]
    medium: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TagNode {
    name: String,
    #[serde(default)]
    is_media_spoiler: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct StudiosConnection {
    #[serde(default)]
    nodes: Vec<StudioNode>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StudioNode {
    name: String,
    #[serde(default)]
    is_animation_studio: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
struct RelationsConnection {
    #[serde(default)]
    edges: Vec<RelationEdge>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelationEdge {
    relation_type: Option<String>,
    node: Option<RelatedMediaNode>,
}

#[derive(Debug, Clone, Deserialize)]
struct RelatedMediaNode {
    id: i64,
    #[serde(rename = "type", default)]
    media_type: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AniListMediaNode {
    id: i64,
    #[serde(default)]
    id_mal: Option<i64>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    title: Option<TitleNode>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    season_year: Option<u32>,
    #[serde(default)]
    start_date: Option<FuzzyDate>,
    #[serde(default)]
    end_date: Option<FuzzyDate>,
    #[serde(default)]
    episodes: Option<u32>,
    #[serde(default)]
    duration: Option<u32>,
    #[serde(default)]
    genres: Vec<String>,
    #[serde(default)]
    tags: Vec<TagNode>,
    #[serde(default)]
    studios: Option<StudiosConnection>,
    #[serde(default)]
    average_score: Option<f32>,
    #[serde(default)]
    cover_image: Option<CoverImageNode>,
    #[serde(default)]
    banner_image: Option<String>,
    #[serde(default)]
    relations: Option<RelationsConnection>,
    #[serde(default)]
    is_adult: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct SingleMediaData {
    #[serde(rename = "Media")]
    media: Option<AniListMediaNode>,
}

#[derive(Debug, Deserialize)]
struct PageMediaData {
    #[serde(rename = "Page")]
    page: Option<MediaPageNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MediaPageNode {
    #[serde(default)]
    page_info: Option<PageInfoNode>,
    #[serde(default)]
    media: Vec<AniListMediaNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfoNode {
    #[serde(default)]
    current_page: Option<u32>,
    #[serde(default)]
    has_next_page: Option<bool>,
    #[serde(default)]
    total: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct EpisodesQueryData {
    #[serde(rename = "Media")]
    media: Option<EpisodesMediaNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EpisodesMediaNode {
    id: i64,
    #[serde(default)]
    episodes: Option<u32>,
    #[serde(default)]
    duration: Option<u32>,
    #[serde(default)]
    airing_schedule: Option<AiringScheduleConnection>,
    #[serde(default)]
    streaming_episodes: Vec<StreamingEpisodeNode>,
}

#[derive(Debug, Deserialize)]
struct AiringScheduleConnection {
    #[serde(default)]
    nodes: Vec<AiringScheduleNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AiringScheduleNode {
    episode: u32,
    airing_at: i64,
}

#[derive(Debug, Deserialize)]
struct StreamingEpisodeNode {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    thumbnail: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CatalogPageData {
    #[serde(rename = "Page")]
    page: Option<CatalogPageNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogPageNode {
    #[serde(default)]
    page_info: Option<PageInfoNode>,
    #[serde(default)]
    media: Vec<CatalogMediaNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogMediaNode {
    id: i64,
    #[serde(default)]
    average_score: Option<f32>,
}

#[derive(Debug, Deserialize)]
struct RecommendationsPageData {
    #[serde(rename = "Page")]
    page: Option<RecommendationsPageNode>,
}

#[derive(Debug, Deserialize)]
struct RecommendationsPageNode {
    #[serde(default)]
    media: Vec<SeedMediaRecommendationsNode>,
}

#[derive(Debug, Deserialize)]
struct SeedMediaRecommendationsNode {
    id: i64,
    #[serde(default)]
    title: Option<TitleNode>,
    #[serde(default)]
    recommendations: Option<RecommendationsConnection>,
}

#[derive(Debug, Deserialize)]
struct RecommendationsConnection {
    #[serde(default)]
    nodes: Vec<RecommendationEdgeNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecommendationEdgeNode {
    #[serde(default)]
    rating: Option<i64>,
    #[serde(default)]
    media_recommendation: Option<RecommendedTargetNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecommendedTargetNode {
    id: i64,
    #[serde(rename = "type", default)]
    media_type: Option<String>,
    #[serde(default)]
    average_score: Option<f32>,
}

/// Paginated GraphQL response metadata.
#[derive(Debug, Clone, Default)]
pub struct PageMeta {
    /// Next page token (empty when no more pages exist).
    pub next_page_token: String,
    /// Optional total item count reported by AniList.
    pub total_size: Option<u64>,
}

const MEDIA_FIELDS_FRAGMENT: &str = r#"
    id
    idMal
    format
    status
    title { english romaji native }
    description(asHtml: false)
    seasonYear
    startDate { year month day }
    endDate { year month day }
    episodes
    duration
    genres
    tags { name isMediaSpoiler }
    studios(isMain: true) { nodes { name isAnimationStudio } }
    averageScore
    coverImage { extraLarge large medium }
    bannerImage
    isAdult
    relations {
        edges {
            relationType(version: 2)
            node { id type }
        }
    }
"#;

/// Execute an AniList GraphQL request and record live `X-RateLimit-*` headers.
pub async fn execute_graphql<T: for<'de> Deserialize<'de>>(
    client: &reqwest::Client,
    graphql_url: &str,
    access_token: Option<&str>,
    query: &str,
    variables: Value,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<T, AniListError> {
    let mut req = client
        .post(graphql_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&GraphQlRequest { query, variables });

    if let Some(token) = access_token.map(str::trim).filter(|t| !t.is_empty()) {
        req = req.bearer_auth(token);
    }

    let response = req
        .send()
        .await
        .map_err(|err| AniListError::Upstream(format!("GraphQL request failed: {err}")))?;

    if let Some(snapshot) = parse_rate_limit_headers(response.headers()) {
        let mut guard = rate_limit.write().await;
        *guard = Some(snapshot);
    }

    let status = response.status();
    if status.as_u16() == 404 {
        return Err(AniListError::NotFound("AniList entry not found".into()));
    }
    if status.as_u16() == 429 {
        return Err(AniListError::RateLimited(
            "AniList GraphQL API returned HTTP 429 Too Many Requests".into(),
        ));
    }
    if !status.is_success() {
        return Err(AniListError::Upstream(format!(
            "AniList GraphQL returned HTTP {}",
            status.as_u16()
        )));
    }

    let envelope: GraphQlEnvelope<T> = response
        .json()
        .await
        .map_err(|err| AniListError::Upstream(format!("invalid AniList GraphQL JSON: {err}")))?;

    if !envelope.errors.is_empty() {
        if envelope.errors.iter().any(|e| e.status == Some(404)) {
            return Err(AniListError::NotFound(envelope.errors[0].message.clone()));
        }
        let msgs: Vec<String> = envelope.errors.into_iter().map(|e| e.message).collect();
        return Err(AniListError::Upstream(msgs.join("; ")));
    }

    envelope
        .data
        .ok_or_else(|| AniListError::Upstream("AniList GraphQL returned null data".into()))
}

/// Lightweight GraphQL reachability ping used by `HealthCheck`.
pub async fn ping_graphql(
    client: &reqwest::Client,
    graphql_url: &str,
    access_token: Option<&str>,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<(), AniListError> {
    let _data: Value = execute_graphql(
        client,
        graphql_url,
        access_token,
        "query HealthPing { __typename }",
        json!({}),
        rate_limit,
    )
    .await?;
    Ok(())
}

/// Fetch full metadata and directed relations for a single AniList/MAL anime ID.
pub async fn fetch_single_media(
    client: &reqwest::Client,
    graphql_url: &str,
    access_token: Option<&str>,
    external_id: &ExternalId,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<MediaMetadata, AniListError> {
    let numeric_id: i64 = external_id.value.trim().parse().map_err(|_| {
        AniListError::InvalidArgument(format!("non-numeric external_id `{}`", external_id.value))
    })?;

    let mut vars = serde_json::Map::new();
    match external_id.provider.to_ascii_lowercase().as_str() {
        "" | ANILIST_PROVIDER => {
            vars.insert("id".to_owned(), json!(numeric_id));
        }
        MAL_PROVIDER => {
            vars.insert("idMal".to_owned(), json!(numeric_id));
        }
        other => {
            return Err(AniListError::InvalidArgument(format!(
                "unsupported id provider `{other}`; expected `anilist` or `mal`"
            )));
        }
    }

    let query = format!(
        "query GetAnimeMedia($id: Int, $idMal: Int) {{ Media(id: $id, idMal: $idMal, type: ANIME) {{ {MEDIA_FIELDS_FRAGMENT} }} }}"
    );

    let data: SingleMediaData = execute_graphql(
        client,
        graphql_url,
        access_token,
        &query,
        Value::Object(vars),
        rate_limit,
    )
    .await?;

    let media = data.media.ok_or_else(|| {
        AniListError::NotFound(format!(
            "AniList anime `{}` ({}) not found",
            external_id.value, external_id.provider
        ))
    })?;

    Ok(map_media_to_proto(&media))
}

/// Fetch metadata in batches using AniList `Page(media(id_in: ...))`.
pub async fn fetch_batch_media(
    client: &reqwest::Client,
    graphql_url: &str,
    access_token: Option<&str>,
    external_ids: &[ExternalId],
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<Vec<MediaMetadata>, AniListError> {
    let mut anilist_ids = Vec::new();
    let mut mal_ids = Vec::new();

    for ext in external_ids {
        let Ok(num) = ext.value.trim().parse::<i64>() else {
            continue;
        };
        match ext.provider.to_ascii_lowercase().as_str() {
            "" | ANILIST_PROVIDER => anilist_ids.push(num),
            MAL_PROVIDER => mal_ids.push(num),
            _ => {}
        }
    }

    let mut results = Vec::new();
    let chunk_size = usize::try_from(MAX_BATCH_SIZE).unwrap_or(50);

    if !anilist_ids.is_empty() {
        let query = format!(
            "query BatchAnimeById($ids: [Int], $perPage: Int) {{ Page(page: 1, perPage: $perPage) {{ media(id_in: $ids, type: ANIME) {{ {MEDIA_FIELDS_FRAGMENT} }} }} }}"
        );
        for chunk in anilist_ids.chunks(chunk_size) {
            let data: PageMediaData = execute_graphql(
                client,
                graphql_url,
                access_token,
                &query,
                json!({ "ids": chunk, "perPage": chunk.len() }),
                rate_limit,
            )
            .await?;
            if let Some(page) = data.page {
                results.extend(page.media.iter().map(map_media_to_proto));
            }
        }
    }

    if !mal_ids.is_empty() {
        let query = format!(
            "query BatchAnimeByMalId($ids: [Int], $perPage: Int) {{ Page(page: 1, perPage: $perPage) {{ media(idMal_in: $ids, type: ANIME) {{ {MEDIA_FIELDS_FRAGMENT} }} }} }}"
        );
        for chunk in mal_ids.chunks(chunk_size) {
            let data: PageMediaData = execute_graphql(
                client,
                graphql_url,
                access_token,
                &query,
                json!({ "ids": chunk, "perPage": chunk.len() }),
                rate_limit,
            )
            .await?;
            if let Some(page) = data.page {
                results.extend(page.media.iter().map(map_media_to_proto));
            }
        }
    }

    Ok(results)
}

/// Fetch episode metadata from AniList `airingSchedule` and `streamingEpisodes`.
pub async fn fetch_episodes_metadata(
    client: &reqwest::Client,
    graphql_url: &str,
    access_token: Option<&str>,
    external_id: &ExternalId,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<Vec<EpisodeMetadata>, AniListError> {
    let numeric_id: i64 = external_id.value.trim().parse().map_err(|_| {
        AniListError::InvalidArgument(format!("non-numeric external_id `{}`", external_id.value))
    })?;

    let mut vars = serde_json::Map::new();
    match external_id.provider.to_ascii_lowercase().as_str() {
        "" | ANILIST_PROVIDER => {
            vars.insert("id".to_owned(), json!(numeric_id));
        }
        MAL_PROVIDER => {
            vars.insert("idMal".to_owned(), json!(numeric_id));
        }
        other => {
            return Err(AniListError::InvalidArgument(format!(
                "unsupported id provider `{other}`"
            )));
        }
    }

    const QUERY: &str = r#"query AnimeEpisodes($id: Int, $idMal: Int) {
        Media(id: $id, idMal: $idMal, type: ANIME) {
            id
            episodes
            duration
            airingSchedule(perPage: 100) {
                nodes { episode airingAt }
            }
            streamingEpisodes { title thumbnail }
        }
    }"#;

    let data: EpisodesQueryData = execute_graphql(
        client,
        graphql_url,
        access_token,
        QUERY,
        Value::Object(vars),
        rate_limit,
    )
    .await?;

    let media = data
        .media
        .ok_or_else(|| AniListError::NotFound("AniList anime entry not found".into()))?;

    let runtime_seconds = media.duration.map(|m| m.saturating_mul(60));
    let mut by_ep: BTreeMap<u32, EpisodeMetadata> = BTreeMap::new();

    if let Some(schedule) = media.airing_schedule {
        for node in schedule.nodes {
            let ep = by_ep
                .entry(node.episode)
                .or_insert_with(|| empty_episode_metadata(media.id, node.episode, runtime_seconds));
            ep.aired_at = MessageField::some(Timestamp {
                seconds: node.airing_at,
                nanos: 0,
                ..Default::default()
            });
        }
    }

    for (idx, stream_ep) in media.streaming_episodes.into_iter().enumerate() {
        let ep_num = stream_ep
            .title
            .as_deref()
            .and_then(parse_episode_number_from_title)
            .unwrap_or_else(|| u32::try_from(idx.saturating_add(1)).unwrap_or(u32::MAX));
        let ep = by_ep
            .entry(ep_num)
            .or_insert_with(|| empty_episode_metadata(media.id, ep_num, runtime_seconds));

        if let Some(title) = stream_ep.title.filter(|s| !s.trim().is_empty()) {
            ep.titles.push(LocalizedText {
                language: "en".to_owned(),
                value: title,
                ..Default::default()
            });
        }
        if let Some(thumb) = stream_ep.thumbnail.filter(|s| !s.trim().is_empty()) {
            ep.artwork.push(Artwork {
                kind: "thumbnail".to_owned(),
                url: thumb,
                language: String::new(),
                source_plugin_id: PLUGIN_ID.to_owned(),
                ..Default::default()
            });
        }
    }

    if by_ep.is_empty()
        && let Some(total) = media.episodes
    {
        for num in 1..=total {
            by_ep.insert(num, empty_episode_metadata(media.id, num, runtime_seconds));
        }
    }

    Ok(by_ep.into_values().collect())
}

/// Shared outbound GraphQL execution context.
pub struct GraphQlContext<'a> {
    /// Reusable `reqwest` HTTP client.
    pub client: &'a reqwest::Client,
    /// AniList GraphQL endpoint URL.
    pub graphql_url: &'a str,
    /// Optional AniList bearer access token.
    pub access_token: Option<&'a str>,
    /// Shared rate-limit snapshot updated from response headers.
    pub rate_limit: &'a RwLock<Option<RateLimitSnapshot>>,
}

/// Search AniList Anime entries by text query and optional release year.
pub async fn search_media(
    ctx: &GraphQlContext<'_>,
    query_text: &str,
    release_year: Option<u32>,
    page_num: u32,
    per_page: u32,
) -> Result<(Vec<MediaMetadata>, PageMeta), AniListError> {
    if query_text.trim().is_empty() {
        return Err(AniListError::InvalidArgument(
            "search query must not be empty".into(),
        ));
    }

    let query = format!(
        "query SearchAnime($search: String, $seasonYear: Int, $page: Int, $perPage: Int) {{ Page(page: $page, perPage: $perPage) {{ pageInfo {{ currentPage hasNextPage total }} media(search: $search, type: ANIME, seasonYear: $seasonYear, sort: [SEARCH_MATCH, POPULARITY_DESC]) {{ {MEDIA_FIELDS_FRAGMENT} }} }} }}"
    );

    let mut vars = serde_json::Map::new();
    vars.insert("search".to_owned(), json!(query_text.trim()));
    vars.insert("page".to_owned(), json!(page_num));
    vars.insert("perPage".to_owned(), json!(per_page));
    if let Some(year) = release_year {
        vars.insert("seasonYear".to_owned(), json!(year));
    }

    let data: PageMediaData = execute_graphql(
        ctx.client,
        ctx.graphql_url,
        ctx.access_token,
        &query,
        Value::Object(vars),
        ctx.rate_limit,
    )
    .await?;

    let Some(page) = data.page else {
        return Ok((Vec::new(), PageMeta::default()));
    };

    let items = page.media.iter().map(map_media_to_proto).collect();
    let page_meta = build_page_meta(page.page_info.as_ref(), page_num);
    Ok((items, page_meta))
}

/// Fetch a catalog page (`anilist_trending_anime`, `anilist_seasonal_popular`, `anilist_top_rated`).
pub async fn fetch_catalog(
    ctx: &GraphQlContext<'_>,
    catalog_id: &str,
    filters: &HashMap<String, String>,
    page_num: u32,
    per_page: u32,
) -> Result<(Vec<CatalogEntry>, PageMeta), AniListError> {
    let (sort, default_season, reason) = match catalog_id {
        "anilist_trending_anime" | "trending" => (
            vec!["TRENDING_DESC", "POPULARITY_DESC"],
            false,
            "Trending on AniList",
        ),
        "anilist_seasonal_popular" | "seasonal_popular" => {
            (vec!["POPULARITY_DESC"], true, "Seasonal popular on AniList")
        }
        "anilist_top_rated" | "top_rated" => (
            vec!["SCORE_DESC", "POPULARITY_DESC"],
            false,
            "Top rated on AniList",
        ),
        other => {
            return Err(AniListError::NotFound(format!(
                "unknown AniList catalog `{other}`"
            )));
        }
    };

    let mut vars = serde_json::Map::new();
    vars.insert("page".to_owned(), json!(page_num));
    vars.insert("perPage".to_owned(), json!(per_page));
    vars.insert("sort".to_owned(), json!(sort));

    if let Some(raw_adult) = filters.get("is_adult") {
        if let Ok(is_adult) = raw_adult.trim().parse::<bool>() {
            vars.insert("isAdult".to_owned(), json!(is_adult));
        }
    } else {
        vars.insert("isAdult".to_owned(), json!(false));
    }

    if let Some(genre) = filters
        .get("genre")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        vars.insert("genre".to_owned(), json!(genre));
    }
    if let Some(format) = filters
        .get("format")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        vars.insert("format".to_owned(), json!(format.to_ascii_uppercase()));
    }

    let season_filter = filters
        .get("season")
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty());
    let year_filter = filters
        .get("season_year")
        .and_then(|s| s.trim().parse::<i32>().ok());

    if default_season || season_filter.is_some() || year_filter.is_some() {
        let (cur_season, cur_year) = current_anime_season_and_year();
        vars.insert(
            "season".to_owned(),
            json!(season_filter.unwrap_or_else(|| cur_season.to_owned())),
        );
        vars.insert(
            "seasonYear".to_owned(),
            json!(year_filter.unwrap_or(cur_year)),
        );
    }

    const QUERY: &str = r#"query FetchAnimeCatalog(
        $page: Int,
        $perPage: Int,
        $sort: [MediaSort],
        $isAdult: Boolean,
        $genre: String,
        $format: MediaFormat,
        $season: MediaSeason,
        $seasonYear: Int
    ) {
        Page(page: $page, perPage: $perPage) {
            pageInfo { currentPage hasNextPage total }
            media(
                type: ANIME,
                sort: $sort,
                isAdult: $isAdult,
                genre: $genre,
                format: $format,
                season: $season,
                seasonYear: $seasonYear
            ) {
                id
                averageScore
            }
        }
    }"#;

    let data: CatalogPageData = execute_graphql(
        ctx.client,
        ctx.graphql_url,
        ctx.access_token,
        QUERY,
        Value::Object(vars),
        ctx.rate_limit,
    )
    .await?;

    let Some(page) = data.page else {
        return Ok((Vec::new(), PageMeta::default()));
    };

    let entries = page
        .media
        .into_iter()
        .map(|m| CatalogEntry {
            external_id: MessageField::some(ExternalId {
                provider: ANILIST_PROVIDER.to_owned(),
                domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                value: m.id.to_string(),
                confidence: 1.0,
                source_plugin_id: PLUGIN_ID.to_owned(),
                ..Default::default()
            }),
            score_hint: m.average_score,
            reason: reason.to_owned(),
            ..Default::default()
        })
        .collect();

    let page_meta = build_page_meta(page.page_info.as_ref(), page_num);
    Ok((entries, page_meta))
}

/// Query AniList `Media.recommendations` seeded from profile library entries.
pub async fn fetch_recommendations(
    client: &reqwest::Client,
    graphql_url: &str,
    access_token: Option<&str>,
    seeds: &[RecommendationSeed],
    offset: usize,
    limit: usize,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<(Vec<CatalogEntry>, PageMeta), AniListError> {
    let mut seed_weights: BTreeMap<i64, f32> = BTreeMap::new();
    let mut seed_id_set: BTreeSet<i64> = BTreeSet::new();

    for seed in seeds {
        let Some(ext) = seed.external_id.as_option() else {
            continue;
        };
        if !ext.provider.is_empty() && !ext.provider.eq_ignore_ascii_case(ANILIST_PROVIDER) {
            continue;
        }
        let Ok(media_id) = ext.value.trim().parse::<i64>() else {
            continue;
        };
        let weight = seed
            .score_normalized
            .map(|s| (f32::from(u16::try_from(s.min(100)).unwrap_or(100)) / 50.0).max(0.5))
            .unwrap_or(1.0);
        seed_id_set.insert(media_id);
        seed_weights
            .entry(media_id)
            .and_modify(|w| *w = w.max(weight))
            .or_insert(weight);
    }

    if seed_id_set.is_empty() {
        return Ok((Vec::new(), PageMeta::default()));
    }

    let seed_ids: Vec<i64> = seed_id_set.iter().copied().take(25).collect();

    const QUERY: &str = r#"query SeededRecommendations($ids: [Int], $perPage: Int) {
        Page(page: 1, perPage: $perPage) {
            media(id_in: $ids, type: ANIME) {
                id
                title { english romaji }
                recommendations(sort: [RATING_DESC], perPage: 10) {
                    nodes {
                        rating
                        mediaRecommendation {
                            id
                            type
                            averageScore
                        }
                    }
                }
            }
        }
    }"#;

    let data: RecommendationsPageData = execute_graphql(
        client,
        graphql_url,
        access_token,
        QUERY,
        json!({ "ids": seed_ids, "perPage": seed_ids.len() }),
        rate_limit,
    )
    .await?;

    struct AggregatedRec {
        target_id: i64,
        weighted_score: f32,
        average_score: Option<f32>,
        seed_title: String,
    }

    let mut aggregated: BTreeMap<i64, AggregatedRec> = BTreeMap::new();

    if let Some(page) = data.page {
        for seed_media in page.media {
            let weight = seed_weights.get(&seed_media.id).copied().unwrap_or(1.0);
            let seed_title = seed_media
                .title
                .as_ref()
                .and_then(|t| t.english.as_ref().or(t.romaji.as_ref()))
                .cloned()
                .unwrap_or_else(|| format!("AniList #{}", seed_media.id));

            let Some(recs) = seed_media.recommendations else {
                continue;
            };
            for node in recs.nodes {
                let Some(target) = node.media_recommendation else {
                    continue;
                };
                if target
                    .media_type
                    .as_deref()
                    .is_some_and(|t| !t.eq_ignore_ascii_case("ANIME"))
                {
                    continue;
                }
                if seed_id_set.contains(&target.id) {
                    continue;
                }
                let rating = node.rating.unwrap_or(1).max(1) as f32;
                let contribution = rating * weight;

                aggregated
                    .entry(target.id)
                    .and_modify(|existing| {
                        existing.weighted_score += contribution;
                        if existing.average_score.is_none() {
                            existing.average_score = target.average_score;
                        }
                    })
                    .or_insert_with(|| AggregatedRec {
                        target_id: target.id,
                        weighted_score: contribution,
                        average_score: target.average_score,
                        seed_title: seed_title.clone(),
                    });
            }
        }
    }

    let mut ranked: Vec<AggregatedRec> = aggregated.into_values().collect();
    ranked.sort_by(|a, b| {
        b.weighted_score
            .total_cmp(&a.weighted_score)
            .then_with(|| a.target_id.cmp(&b.target_id))
    });

    let total_size = u64::try_from(ranked.len()).unwrap_or(u64::MAX);
    let paged: Vec<CatalogEntry> = ranked
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|rec| CatalogEntry {
            external_id: MessageField::some(ExternalId {
                provider: ANILIST_PROVIDER.to_owned(),
                domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                value: rec.target_id.to_string(),
                confidence: 1.0,
                source_plugin_id: PLUGIN_ID.to_owned(),
                ..Default::default()
            }),
            score_hint: rec.average_score.or(Some(rec.weighted_score)),
            reason: format!("Recommended because you watched {}", rec.seed_title),
            ..Default::default()
        })
        .collect();

    let next_offset = offset.saturating_add(paged.len());
    let next_page_token = if u64::try_from(next_offset).unwrap_or(u64::MAX) < total_size {
        next_offset.to_string()
    } else {
        String::new()
    };

    Ok((
        paged,
        PageMeta {
            next_page_token,
            total_size: Some(total_size),
        },
    ))
}

fn map_media_to_proto(node: &AniListMediaNode) -> MediaMetadata {
    let mut external_ids = vec![ExternalId {
        provider: ANILIST_PROVIDER.to_owned(),
        domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
        value: node.id.to_string(),
        confidence: 1.0,
        source_plugin_id: PLUGIN_ID.to_owned(),
        ..Default::default()
    }];

    if let Some(mal_id) = node.id_mal {
        external_ids.push(ExternalId {
            provider: MAL_PROVIDER.to_owned(),
            domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
            value: mal_id.to_string(),
            confidence: 0.95,
            source_plugin_id: PLUGIN_ID.to_owned(),
            ..Default::default()
        });
    }

    let mut titles = Vec::new();
    if let Some(title) = &node.title {
        if let Some(en) = title.english.as_deref().filter(|s| !s.trim().is_empty()) {
            titles.push(LocalizedText {
                language: "en".to_owned(),
                value: en.to_owned(),
                ..Default::default()
            });
        }
        if let Some(romaji) = title.romaji.as_deref().filter(|s| !s.trim().is_empty()) {
            titles.push(LocalizedText {
                language: "ja-Latn".to_owned(),
                value: romaji.to_owned(),
                ..Default::default()
            });
        }
        if let Some(native) = title.native.as_deref().filter(|s| !s.trim().is_empty()) {
            titles.push(LocalizedText {
                language: "ja".to_owned(),
                value: native.to_owned(),
                ..Default::default()
            });
        }
    }

    let synopses = match node
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(desc) => vec![LocalizedText {
            language: "en".to_owned(),
            value: desc.to_owned(),
            ..Default::default()
        }],
        None => Vec::new(),
    };

    let release_year = node.season_year.or_else(|| {
        node.start_date
            .as_ref()
            .and_then(|d| d.year)
            .and_then(|y| u32::try_from(y).ok())
    });

    let started_at = node.start_date.as_ref().and_then(fuzzy_date_to_timestamp);
    let ended_at = node.end_date.as_ref().and_then(fuzzy_date_to_timestamp);

    let tags: Vec<String> = node
        .tags
        .iter()
        .filter(|t| !t.is_media_spoiler && !t.name.trim().is_empty())
        .map(|t| t.name.clone())
        .collect();

    let studios: Vec<String> = node
        .studios
        .as_ref()
        .map(|conn| {
            conn.nodes
                .iter()
                .filter(|s| s.is_animation_studio.unwrap_or(true) && !s.name.trim().is_empty())
                .map(|s| s.name.clone())
                .collect()
        })
        .unwrap_or_default();

    let mut artwork = Vec::new();
    if let Some(cover) = &node.cover_image
        && let Some(poster_url) = cover
            .extra_large
            .as_deref()
            .or(cover.large.as_deref())
            .or(cover.medium.as_deref())
            .filter(|s| !s.trim().is_empty())
    {
        artwork.push(Artwork {
            kind: "poster".to_owned(),
            url: poster_url.to_owned(),
            language: String::new(),
            source_plugin_id: PLUGIN_ID.to_owned(),
            ..Default::default()
        });
    }
    if let Some(banner_url) = node
        .banner_image
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        artwork.push(Artwork {
            kind: "banner".to_owned(),
            url: banner_url.to_owned(),
            language: String::new(),
            source_plugin_id: PLUGIN_ID.to_owned(),
            ..Default::default()
        });
    }

    let relations: Vec<MediaRelation> = node
        .relations
        .as_ref()
        .map(|conn| {
            conn.edges
                .iter()
                .filter_map(|edge| {
                    let rel_type = map_relation_type(edge.relation_type.as_deref()?)?;
                    let target = edge.node.as_ref()?;
                    let target_domain = match target.media_type.as_deref() {
                        None | Some("ANIME") => MediaDomain::MEDIA_DOMAIN_ANIME,
                        Some(_) => MediaDomain::MEDIA_DOMAIN_UNSPECIFIED,
                    };
                    Some(MediaRelation {
                        relation_type: EnumValue::from(rel_type),
                        target_external_id: MessageField::some(ExternalId {
                            provider: ANILIST_PROVIDER.to_owned(),
                            domain: EnumValue::from(target_domain),
                            value: target.id.to_string(),
                            confidence: 1.0,
                            source_plugin_id: PLUGIN_ID.to_owned(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    // Domain invariant: every AniList anime entry (including MOVIE format) remains MEDIA_DOMAIN_ANIME.
    MediaMetadata {
        domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
        external_ids,
        anime_format: EnumValue::from(map_anime_format(node.format.as_deref())),
        release_status: EnumValue::from(map_release_status(node.status.as_deref())),
        titles,
        synopses,
        release_year,
        started_at: started_at
            .map(MessageField::some)
            .unwrap_or_else(MessageField::none),
        ended_at: ended_at
            .map(MessageField::some)
            .unwrap_or_else(MessageField::none),
        total_episodes: node.episodes,
        runtime_seconds: node.duration.map(|m| m.saturating_mul(60)),
        genres: node.genres.clone(),
        tags,
        studios,
        community_score: node.average_score,
        artwork,
        relations,
        is_adult: node.is_adult.unwrap_or(false),
        ..Default::default()
    }
}

/// Map an AniList `MediaFormat` string to Suyori's [`AnimeFormat`].
pub fn map_anime_format(raw: Option<&str>) -> AnimeFormat {
    match raw.unwrap_or_default() {
        "TV" | "TV_SHORT" => AnimeFormat::ANIME_FORMAT_TV,
        "MOVIE" => AnimeFormat::ANIME_FORMAT_MOVIE,
        "OVA" => AnimeFormat::ANIME_FORMAT_OVA,
        "ONA" => AnimeFormat::ANIME_FORMAT_ONA,
        "SPECIAL" => AnimeFormat::ANIME_FORMAT_SPECIAL,
        "MUSIC" => AnimeFormat::ANIME_FORMAT_MUSIC,
        _ => AnimeFormat::ANIME_FORMAT_UNSPECIFIED,
    }
}

/// Map an AniList `MediaStatus` string to Suyori's [`ReleaseStatus`].
pub fn map_release_status(raw: Option<&str>) -> ReleaseStatus {
    match raw.unwrap_or_default() {
        "RELEASING" => ReleaseStatus::RELEASE_STATUS_RELEASING,
        "FINISHED" => ReleaseStatus::RELEASE_STATUS_FINISHED,
        "NOT_YET_RELEASED" => ReleaseStatus::RELEASE_STATUS_NOT_YET_RELEASED,
        "CANCELLED" => ReleaseStatus::RELEASE_STATUS_CANCELLED,
        "HIATUS" => ReleaseStatus::RELEASE_STATUS_HIATUS,
        _ => ReleaseStatus::RELEASE_STATUS_UNSPECIFIED,
    }
}

/// Map an AniList `MediaRelation` string to Suyori's directed [`RelationType`].
pub fn map_relation_type(raw: &str) -> Option<RelationType> {
    match raw {
        "PREQUEL" => Some(RelationType::RELATION_TYPE_PREQUEL),
        "SEQUEL" => Some(RelationType::RELATION_TYPE_SEQUEL),
        "SIDE_STORY" => Some(RelationType::RELATION_TYPE_SIDE_STORY),
        "SPIN_OFF" => Some(RelationType::RELATION_TYPE_SPIN_OFF),
        "ADAPTATION" => Some(RelationType::RELATION_TYPE_ADAPTATION),
        "PARENT" => Some(RelationType::RELATION_TYPE_PARENT),
        "SUMMARY" => Some(RelationType::RELATION_TYPE_SUMMARY),
        "ALTERNATIVE" => Some(RelationType::RELATION_TYPE_ALTERNATIVE),
        "COMPILATION" => Some(RelationType::RELATION_TYPE_COLLECTION),
        _ => None,
    }
}

fn empty_episode_metadata(
    media_id: i64,
    episode_number: u32,
    runtime_seconds: Option<u32>,
) -> EpisodeMetadata {
    EpisodeMetadata {
        episode_ref: MessageField::some(EpisodeRef {
            canonical_episode_id: String::new(),
            canonical_media_id: String::new(),
            kind: EnumValue::from(EpisodeKind::EPISODE_KIND_REGULAR),
            season_number: None,
            episode_number,
            absolute_number: Some(episode_number),
            external_ids: vec![ExternalId {
                provider: ANILIST_PROVIDER.to_owned(),
                domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                value: format!("{media_id}:{episode_number}"),
                confidence: 1.0,
                source_plugin_id: PLUGIN_ID.to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        }),
        runtime_seconds,
        ..Default::default()
    }
}

fn parse_episode_number_from_title(title: &str) -> Option<u32> {
    let trimmed = title.trim();
    let rest = trimmed
        .strip_prefix("Episode ")
        .or_else(|| trimmed.strip_prefix("episode "))?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn build_page_meta(info: Option<&PageInfoNode>, requested_page: u32) -> PageMeta {
    let Some(info) = info else {
        return PageMeta::default();
    };
    let current = info.current_page.unwrap_or(requested_page);
    let next_page_token = if info.has_next_page.unwrap_or(false) {
        current.saturating_add(1).to_string()
    } else {
        String::new()
    };
    PageMeta {
        next_page_token,
        total_size: info.total,
    }
}

fn current_anime_season_and_year() -> (&'static str, i32) {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let Ok(dt) = OffsetDateTime::from_unix_timestamp(i64::try_from(now_secs).unwrap_or(0)) else {
        return ("WINTER", 2026);
    };
    let season = match dt.month() {
        Month::January | Month::February | Month::March => "WINTER",
        Month::April | Month::May | Month::June => "SPRING",
        Month::July | Month::August | Month::September => "SUMMER",
        Month::October | Month::November | Month::December => "FALL",
    };
    (season, dt.year())
}

fn fuzzy_date_to_timestamp(fuzzy: &FuzzyDate) -> Option<Timestamp> {
    let year = fuzzy.year?;
    let month_num = fuzzy.month.unwrap_or(1);
    let day = fuzzy.day.unwrap_or(1);
    let month = Month::try_from(month_num).ok()?;
    let date = Date::from_calendar_date(year, month, day).ok()?;
    let dt = date.midnight().assume_utc();
    Some(Timestamp {
        seconds: dt.unix_timestamp(),
        nanos: 0,
        ..Default::default()
    })
}

fn parse_rate_limit_headers(headers: &reqwest::header::HeaderMap) -> Option<RateLimitSnapshot> {
    let limit = header_u32(headers, "x-ratelimit-limit")?;
    let remaining = header_u32(headers, "x-ratelimit-remaining").unwrap_or(0);

    let reset_at = if let Some(epoch_secs) = header_i64(headers, "x-ratelimit-reset") {
        Some(Timestamp {
            seconds: epoch_secs,
            nanos: 0,
            ..Default::default()
        })
    } else if let Some(retry_after) = header_u64(headers, "retry-after") {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Some(Timestamp {
            seconds: i64::try_from(now.saturating_add(retry_after)).unwrap_or(i64::MAX),
            nanos: 0,
            ..Default::default()
        })
    } else {
        None
    };

    Some(RateLimitSnapshot {
        limit,
        remaining,
        reset_at,
    })
}

fn header_u32(headers: &reqwest::header::HeaderMap, name: &str) -> Option<u32> {
    headers.get(name)?.to_str().ok()?.trim().parse().ok()
}

fn header_u64(headers: &reqwest::header::HeaderMap, name: &str) -> Option<u64> {
    headers.get(name)?.to_str().ok()?.trim().parse().ok()
}

fn header_i64(headers: &reqwest::header::HeaderMap, name: &str) -> Option<i64> {
    headers.get(name)?.to_str().ok()?.trim().parse().ok()
}
