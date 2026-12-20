//! High-level AniList GraphQL metadata queries (single, batch, paginated episodes, search).

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use suyori_contracts::suyori::common::v1::{Artwork, ExternalId, LocalizedText};
use suyori_contracts::suyori::plugin::v1::{EpisodeMetadata, MediaMetadata};

use crate::graphql::{
    ANILIST_PROVIDER, Airing, AniListError, AniListMediaNode, GraphQlContext, MAL_PROVIDER,
    MAX_BATCH_SIZE, MEDIA_FIELDS_FRAGMENT, PageInfoNode, PageMeta, build_page_meta,
    execute_graphql,
};
use crate::mapper::{
    airing_timestamp, empty_episode_metadata, image_url, map_media_to_proto,
    parse_episode_number_from_title,
};
use crate::service::PLUGIN_ID;

/// AniList maximum nodes returned per `airingSchedule` page.
pub const AIRING_SCHEDULE_PER_PAGE: u32 = 50;
/// Upper safety bound on `airingSchedule` pages (5,000 episodes).
pub const MAX_AIRING_SCHEDULE_PAGES: u32 = 100;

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
    streaming_episodes: Option<Vec<Option<StreamingEpisodeNode>>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AiringScheduleConnection {
    #[serde(default)]
    page_info: Option<PageInfoNode>,
    #[serde(default)]
    nodes: Option<Vec<Option<Airing>>>,
}

#[derive(Debug, Deserialize)]
struct StreamingEpisodeNode {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    thumbnail: Option<String>,
}

/// Lightweight GraphQL reachability ping used by `HealthCheck`.
pub async fn ping_graphql(ctx: &GraphQlContext<'_>) -> Result<(), AniListError> {
    let _data: Value = execute_graphql(ctx, "query HealthPing { __typename }", json!({})).await?;
    Ok(())
}

/// Fetch full metadata and directed relations for a single AniList/MAL anime ID.
pub async fn fetch_single_media(
    ctx: &GraphQlContext<'_>,
    external_id: &ExternalId,
) -> Result<MediaMetadata, AniListError> {
    let vars = build_media_lookup_vars(external_id)?;
    let query = format!(
        "query GetAnimeMedia($id: Int, $idMal: Int) {{ Media(id: $id, idMal: $idMal, type: ANIME) {{ {MEDIA_FIELDS_FRAGMENT} }} }}"
    );

    let data: SingleMediaData = execute_graphql(ctx, &query, Value::Object(vars)).await?;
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
    ctx: &GraphQlContext<'_>,
    external_ids: &[ExternalId],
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
            let data: PageMediaData =
                execute_graphql(ctx, &query, json!({ "ids": chunk, "perPage": chunk.len() }))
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
            let data: PageMediaData =
                execute_graphql(ctx, &query, json!({ "ids": chunk, "perPage": chunk.len() }))
                    .await?;
            if let Some(page) = data.page {
                results.extend(page.media.iter().map(map_media_to_proto));
            }
        }
    }

    Ok(results)
}

/// Fetch complete episode metadata from AniList by paginating `airingSchedule(page, perPage: 50)`
/// and merging `streamingEpisodes`.
pub async fn fetch_episodes_metadata(
    ctx: &GraphQlContext<'_>,
    external_id: &ExternalId,
) -> Result<Vec<EpisodeMetadata>, AniListError> {
    let base_vars = build_media_lookup_vars(external_id)?;

    const QUERY: &str = r#"query AnimeEpisodes($id: Int, $idMal: Int, $page: Int, $perPage: Int) {
        Media(id: $id, idMal: $idMal, type: ANIME) {
            id
            episodes
            duration
            airingSchedule(page: $page, perPage: $perPage) {
                pageInfo { currentPage hasNextPage }
                nodes { episode airingAt }
            }
            streamingEpisodes { title thumbnail }
        }
    }"#;

    let mut media_id: i64 = 0;
    let mut total_episodes: Option<u32> = None;
    let mut runtime_seconds: Option<u32> = None;
    let mut by_ep: BTreeMap<u32, EpisodeMetadata> = BTreeMap::new();

    for page in 1..=MAX_AIRING_SCHEDULE_PAGES {
        let mut vars = base_vars.clone();
        vars.insert("page".to_owned(), json!(page));
        vars.insert("perPage".to_owned(), json!(AIRING_SCHEDULE_PER_PAGE));

        let data: EpisodesQueryData = execute_graphql(ctx, QUERY, Value::Object(vars)).await?;
        let media = data
            .media
            .ok_or_else(|| AniListError::NotFound("AniList anime entry not found".into()))?;

        if page == 1 {
            media_id = media.id;
            total_episodes = media.episodes;
            runtime_seconds = media.duration.map(|m| m.saturating_mul(60));
            merge_streaming_episodes(
                &mut by_ep,
                media_id,
                runtime_seconds,
                media
                    .streaming_episodes
                    .unwrap_or_default()
                    .into_iter()
                    .flatten(),
            );
        } else if media.id != media_id {
            return Err(AniListError::Upstream(
                "episode response changed media ID".into(),
            ));
        }

        let mut has_next_page = false;
        if let Some(schedule) = media.airing_schedule {
            let info = schedule.page_info.unwrap_or_default();
            let nodes = schedule.nodes.unwrap_or_default();
            has_next_page = info.has_next_page.unwrap_or(false);
            if info.current_page.is_some_and(|actual| actual != page)
                || (has_next_page && (nodes.is_empty() || page == MAX_AIRING_SCHEDULE_PAGES))
            {
                return Err(AniListError::Upstream("incomplete AniList schedule".into()));
            }
            for node in nodes.into_iter().flatten() {
                let Some(number) = node.episode.filter(|n| *n > 0) else {
                    continue;
                };
                let ep = by_ep
                    .entry(number)
                    .or_insert_with(|| empty_episode_metadata(media_id, number, runtime_seconds));
                if let Some(at) = node.airing_at.and_then(airing_timestamp) {
                    ep.aired_at = Some(at).into();
                }
            }
        }

        if !has_next_page {
            break;
        }
    }

    if let Some(total) = total_episodes {
        if total > AIRING_SCHEDULE_PER_PAGE * MAX_AIRING_SCHEDULE_PAGES {
            return Err(AniListError::Upstream("episode count exceeds limit".into()));
        }
        for num in 1..=total {
            by_ep
                .entry(num)
                .or_insert_with(|| empty_episode_metadata(media_id, num, runtime_seconds));
        }
    }

    Ok(by_ep.into_values().collect())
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

    let mut vars = Map::new();
    vars.insert("search".to_owned(), json!(query_text.trim()));
    vars.insert("page".to_owned(), json!(page_num));
    vars.insert("perPage".to_owned(), json!(per_page));
    if let Some(year) = release_year {
        vars.insert("seasonYear".to_owned(), json!(year));
    }

    let data: PageMediaData = execute_graphql(ctx, &query, Value::Object(vars)).await?;
    let Some(page) = data.page else {
        return Ok((Vec::new(), PageMeta::default()));
    };

    let items = page.media.iter().map(map_media_to_proto).collect();
    let page_meta = build_page_meta(page.page_info.as_ref(), page_num);
    Ok((items, page_meta))
}

fn build_media_lookup_vars(external_id: &ExternalId) -> Result<Map<String, Value>, AniListError> {
    let numeric_id: i64 = external_id.value.trim().parse().map_err(|_| {
        AniListError::InvalidArgument(format!("non-numeric external_id `{}`", external_id.value))
    })?;

    let mut vars = Map::new();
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
    Ok(vars)
}

fn merge_streaming_episodes(
    by_ep: &mut BTreeMap<u32, EpisodeMetadata>,
    media_id: i64,
    runtime_seconds: Option<u32>,
    streaming_episodes: impl Iterator<Item = StreamingEpisodeNode>,
) {
    // Streaming entries can be sparse, duplicated and out of order. The
    // list position is not enough to assign a still to an episode.
    for stream_ep in streaming_episodes {
        let Some(ep_num) = stream_ep
            .title
            .as_deref()
            .and_then(parse_episode_number_from_title)
        else {
            continue;
        };
        let ep = by_ep
            .entry(ep_num)
            .or_insert_with(|| empty_episode_metadata(media_id, ep_num, runtime_seconds));

        if let Some(title) = stream_ep.title.filter(|s| !s.trim().is_empty()) {
            ep.titles.push(LocalizedText {
                language: "en".to_owned(),
                value: title,
                ..Default::default()
            });
        }
        if let Some(thumb) = stream_ep.thumbnail.as_deref().and_then(image_url)
            && !ep.artwork.iter().any(|image| image.url == thumb)
        {
            ep.still_url.get_or_insert_with(|| thumb.clone());
            ep.artwork.push(Artwork {
                kind: "thumbnail".to_owned(),
                url: thumb,
                language: String::new(),
                source_plugin_id: PLUGIN_ID.to_owned(),
                ..Default::default()
            });
        }
    }
}
