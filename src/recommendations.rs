//! Seeded AniList recommendation aggregation with negative-rating filtering and DROPPED seed exclusion.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::json;
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::suyori::common::v1::{ExternalId, MediaDomain, WatchStatus};
use suyori_contracts::suyori::plugin::v1::{CatalogEntry, RecommendationSeed};

use crate::graphql::{
    ANILIST_PROVIDER, AniListError, GraphQlContext, PageMeta, TitleNode, execute_graphql,
};
use crate::service::PLUGIN_ID;

const MAX_SEED_IDS: usize = 25;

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

struct AggregatedRec {
    target_id: i64,
    weighted_score: f32,
    average_score: Option<f32>,
    seed_title: String,
}

/// Query AniList `Media.recommendations` seeded from profile library entries.
///
/// - Excludes `WATCH_STATUS_DROPPED` entries from positive recommendation seeding while still
///   filtering them out of candidate targets so dropped shows are never recommended back.
/// - Skips recommendation edges with non-positive (`<= 0`) or missing AniList community ratings
///   instead of clamping downvotes to `+1`.
pub async fn fetch_recommendations(
    ctx: &GraphQlContext<'_>,
    seeds: &[RecommendationSeed],
    offset: usize,
    limit: usize,
) -> Result<(Vec<CatalogEntry>, PageMeta), AniListError> {
    let mut seed_weights: BTreeMap<i64, f32> = BTreeMap::new();
    let mut excluded_media_ids: BTreeSet<i64> = BTreeSet::new();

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

        // Never recommend back titles already present in the profile's library (including DROPPED).
        excluded_media_ids.insert(media_id);

        if seed.status == EnumValue::from(WatchStatus::WATCH_STATUS_DROPPED) {
            continue;
        }

        let weight = seed
            .score_normalized
            .map(|s| (f32::from(u16::try_from(s.min(100)).unwrap_or(100)) / 50.0).max(0.5))
            .unwrap_or(1.0);
        seed_weights
            .entry(media_id)
            .and_modify(|w| *w = w.max(weight))
            .or_insert(weight);
    }

    if seed_weights.is_empty() {
        return Ok((Vec::new(), PageMeta::default()));
    }

    let mut ranked_seeds: Vec<(i64, f32)> = seed_weights.iter().map(|(&id, &w)| (id, w)).collect();
    ranked_seeds.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let seed_ids: Vec<i64> = ranked_seeds
        .into_iter()
        .take(MAX_SEED_IDS)
        .map(|(id, _)| id)
        .collect();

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
        ctx,
        QUERY,
        json!({ "ids": seed_ids, "perPage": seed_ids.len() }),
    )
    .await?;

    let mut aggregated: BTreeMap<i64, AggregatedRec> = BTreeMap::new();

    if let Some(page) = data.page {
        for seed_media in page.media {
            let Some(&weight) = seed_weights.get(&seed_media.id) else {
                continue;
            };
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
                let Some(raw_rating) = node.rating.filter(|&r| r > 0) else {
                    continue;
                };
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
                if excluded_media_ids.contains(&target.id) {
                    continue;
                }

                let contribution = (raw_rating as f32) * weight;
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
