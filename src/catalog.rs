//! AniList discovery catalog definitions and GraphQL catalog queries.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Map, Value, json};
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::suyori::common::v1::{ExternalId, MediaDomain};
use suyori_contracts::suyori::plugin::v1::{CatalogDescriptor, CatalogEntry};
use time::{Month, OffsetDateTime};

use crate::graphql::{
    ANILIST_PROVIDER, AniListError, GraphQlContext, PageInfoNode, PageMeta, build_page_meta,
    execute_graphql,
};
use crate::service::PLUGIN_ID;

/// Catalog ID for trending Anime on AniList.
pub const CATALOG_TRENDING_ANIME: &str = "anilist_trending_anime";
/// Catalog ID for current season popular Anime on AniList.
pub const CATALOG_SEASONAL_POPULAR: &str = "anilist_seasonal_popular";
/// Catalog ID for highest-rated Anime on AniList.
pub const CATALOG_TOP_RATED: &str = "anilist_top_rated";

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

/// Build the static list of AniList discovery [`CatalogDescriptor`] entries.
pub fn catalog_definitions() -> Vec<CatalogDescriptor> {
    vec![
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
    ]
}

/// Fetch a catalog page (`anilist_trending_anime`, `anilist_seasonal_popular`, `anilist_top_rated`).
///
/// When `season_year` is provided without `season`, queries AniList by `seasonYear` alone without
/// injecting the current calendar quarter as `season`.
pub async fn fetch_catalog(
    ctx: &GraphQlContext<'_>,
    catalog_id: &str,
    filters: &HashMap<String, String>,
    page_num: u32,
    per_page: u32,
) -> Result<(Vec<CatalogEntry>, PageMeta), AniListError> {
    let (sort, default_season, reason) = match catalog_id {
        CATALOG_TRENDING_ANIME | "trending" => (
            vec!["TRENDING_DESC", "POPULARITY_DESC"],
            false,
            "Trending on AniList",
        ),
        CATALOG_SEASONAL_POPULAR | "seasonal_popular" => {
            (vec!["POPULARITY_DESC"], true, "Seasonal popular on AniList")
        }
        CATALOG_TOP_RATED | "top_rated" => (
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

    let mut vars = Map::new();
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

    let season_filter = match filters
        .get("season")
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
    {
        Some(s) if matches!(s.as_str(), "WINTER" | "SPRING" | "SUMMER" | "FALL") => Some(s),
        Some(other) => {
            return Err(AniListError::InvalidArgument(format!(
                "invalid season `{other}`; expected WINTER, SPRING, SUMMER, or FALL"
            )));
        }
        None => None,
    };

    let year_filter =
        match filters
            .get("season_year")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            Some(raw) => Some(raw.parse::<i32>().map_err(|_| {
                AniListError::InvalidArgument(format!("invalid season_year `{raw}`"))
            })?),
            None => None,
        };

    match (season_filter, year_filter) {
        (Some(season), Some(year)) => {
            vars.insert("season".to_owned(), json!(season));
            vars.insert("seasonYear".to_owned(), json!(year));
        }
        (None, Some(year)) => {
            vars.insert("seasonYear".to_owned(), json!(year));
        }
        (Some(season), None) => {
            vars.insert("season".to_owned(), json!(season));
            if default_season {
                let (_, cur_year) = current_anime_season_and_year();
                vars.insert("seasonYear".to_owned(), json!(cur_year));
            }
        }
        (None, None) if default_season => {
            let (cur_season, cur_year) = current_anime_season_and_year();
            vars.insert("season".to_owned(), json!(cur_season));
            vars.insert("seasonYear".to_owned(), json!(cur_year));
        }
        (None, None) => {}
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

    let data: CatalogPageData = execute_graphql(ctx, QUERY, Value::Object(vars)).await?;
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
