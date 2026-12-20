//! AniList GraphQL transport, shared DTOs, pagination metadata, and error mapping.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::RwLock;

use crate::rate_limit::{RateLimitSnapshot, header_retry_after, parse_rate_limit_headers};

/// AniList external ID provider namespace.
pub const ANILIST_PROVIDER: &str = "anilist";
/// MyAnimeList external ID provider namespace returned alongside AniList IDs when present.
pub const MAL_PROVIDER: &str = "mal";
/// Maximum batch size for `BatchGetMediaMetadata`.
pub const MAX_BATCH_SIZE: u32 = 50;

/// Shared GraphQL media selection fragment.
pub(crate) const MEDIA_FIELDS_FRAGMENT: &str = r#"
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
    nextAiringEpisode { episode airingAt }
    isAdult
    relations {
        edges {
            relationType(version: 2)
            node { id type }
        }
    }
"#;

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

/// Paginated GraphQL response metadata.
#[derive(Debug, Clone, Default)]
pub struct PageMeta {
    /// Next page token (empty when no more pages exist).
    pub next_page_token: String,
    /// Optional total item count reported by AniList.
    pub total_size: Option<u64>,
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
pub(crate) struct FuzzyDate {
    pub(crate) year: Option<i32>,
    pub(crate) month: Option<u8>,
    pub(crate) day: Option<u8>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct TitleNode {
    #[serde(default)]
    pub(crate) english: Option<String>,
    #[serde(default)]
    pub(crate) romaji: Option<String>,
    #[serde(default)]
    pub(crate) native: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CoverImageNode {
    #[serde(default)]
    pub(crate) extra_large: Option<String>,
    #[serde(default)]
    pub(crate) large: Option<String>,
    #[serde(default)]
    pub(crate) medium: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TagNode {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) is_media_spoiler: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct StudiosConnection {
    #[serde(default)]
    pub(crate) nodes: Vec<StudioNode>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StudioNode {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) is_animation_studio: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RelationsConnection {
    #[serde(default)]
    pub(crate) edges: Vec<RelationEdge>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RelationEdge {
    pub(crate) relation_type: Option<String>,
    pub(crate) node: Option<RelatedMediaNode>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RelatedMediaNode {
    pub(crate) id: i64,
    #[serde(rename = "type", default)]
    pub(crate) media_type: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Airing {
    pub(crate) episode: Option<u32>,
    pub(crate) airing_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AniListMediaNode {
    pub(crate) id: i64,
    #[serde(default)]
    pub(crate) id_mal: Option<i64>,
    #[serde(default)]
    pub(crate) format: Option<String>,
    #[serde(default)]
    pub(crate) status: Option<String>,
    #[serde(default)]
    pub(crate) title: Option<TitleNode>,
    #[serde(default)]
    pub(crate) description: Option<String>,
    #[serde(default)]
    pub(crate) season_year: Option<u32>,
    #[serde(default)]
    pub(crate) start_date: Option<FuzzyDate>,
    #[serde(default)]
    pub(crate) end_date: Option<FuzzyDate>,
    #[serde(default)]
    pub(crate) episodes: Option<u32>,
    #[serde(default)]
    pub(crate) duration: Option<u32>,
    #[serde(default)]
    pub(crate) genres: Vec<String>,
    #[serde(default)]
    pub(crate) tags: Vec<TagNode>,
    #[serde(default)]
    pub(crate) studios: Option<StudiosConnection>,
    #[serde(default)]
    pub(crate) average_score: Option<f32>,
    #[serde(default)]
    pub(crate) cover_image: Option<CoverImageNode>,
    #[serde(default)]
    pub(crate) banner_image: Option<String>,
    pub(crate) next_airing_episode: Option<Airing>,
    #[serde(default)]
    pub(crate) relations: Option<RelationsConnection>,
    #[serde(default)]
    pub(crate) is_adult: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PageInfoNode {
    #[serde(default)]
    pub(crate) current_page: Option<u32>,
    #[serde(default)]
    pub(crate) has_next_page: Option<bool>,
    #[serde(default)]
    pub(crate) total: Option<u64>,
}

/// Execute an AniList GraphQL request and record live `X-RateLimit-*` / `Retry-After` headers.
pub async fn execute_graphql<T: for<'de> Deserialize<'de>>(
    ctx: &GraphQlContext<'_>,
    query: &str,
    variables: Value,
) -> Result<T, AniListError> {
    let mut req = ctx
        .client
        .post(ctx.graphql_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&GraphQlRequest { query, variables });

    if let Some(token) = ctx.access_token.map(str::trim).filter(|t| !t.is_empty()) {
        req = req.bearer_auth(token);
    }

    let response = req
        .send()
        .await
        .map_err(|err| AniListError::Upstream(format!("GraphQL request failed: {err}")))?;

    let status = response.status();
    let is_rate_limited = status.as_u16() == 429;
    let retry_after = header_retry_after(response.headers());
    {
        let mut guard = ctx.rate_limit.write().await;
        if let Some(snapshot) =
            parse_rate_limit_headers(response.headers(), is_rate_limited, guard.as_ref())
        {
            *guard = Some(snapshot);
        }
    }

    if status.as_u16() == 404 {
        return Err(AniListError::NotFound("AniList entry not found".into()));
    }
    if is_rate_limited {
        let detail = match retry_after {
            Some(secs) => format!(
                "AniList GraphQL API returned HTTP 429 Too Many Requests (retry after {secs}s)"
            ),
            None => "AniList GraphQL API returned HTTP 429 Too Many Requests".into(),
        };
        return Err(AniListError::RateLimited(detail));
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
        if let Some(err) = envelope.errors.iter().find(|e| e.status == Some(429)) {
            return Err(AniListError::RateLimited(err.message.clone()));
        }
        if let Some(err) = envelope.errors.iter().find(|e| e.status == Some(404)) {
            return Err(AniListError::NotFound(err.message.clone()));
        }
        let msgs: Vec<String> = envelope.errors.into_iter().map(|e| e.message).collect();
        return Err(AniListError::Upstream(msgs.join("; ")));
    }

    envelope
        .data
        .ok_or_else(|| AniListError::Upstream("AniList GraphQL returned null data".into()))
}

pub(crate) fn build_page_meta(info: Option<&PageInfoNode>, requested_page: u32) -> PageMeta {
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
