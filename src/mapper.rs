//! AniList -> Suyori Protobuf mappers for Anime metadata, episodes, and relations.

use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::buffa_types::google::protobuf::Timestamp;
use suyori_contracts::suyori::common::v1::{
    AnimeFormat, Artwork, EpisodeKind, EpisodeRef, ExternalId, LocalizedText, MediaDomain,
    RelationType, ReleaseStatus,
};
use suyori_contracts::suyori::plugin::v1::{EpisodeMetadata, MediaMetadata, MediaRelation};
use time::{Date, Month};

use crate::graphql::{ANILIST_PROVIDER, AniListMediaNode, FuzzyDate, MAL_PROVIDER};
use crate::service::PLUGIN_ID;

/// Map an AniList `Media` node into Suyori's [`MediaMetadata`], preserving `MEDIA_DOMAIN_ANIME`.
pub(crate) fn map_media_to_proto(node: &AniListMediaNode) -> MediaMetadata {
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
    let backdrop_url = node.banner_image.as_deref().and_then(image_url);
    if let Some(banner_url) = &backdrop_url {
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

    let next = node.next_airing_episode.as_ref().filter(|_| {
        !matches!(node.status.as_deref(), Some("FINISHED" | "CANCELLED"))
            && node.format.as_deref() != Some("MOVIE")
    });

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
        backdrop_url,
        next_airing_episode: next.and_then(|n| n.episode).filter(|n| *n > 0),
        next_airing_at: next
            .and_then(|n| n.airing_at)
            .and_then(airing_timestamp)
            .into(),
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

pub(crate) fn empty_episode_metadata(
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
            episode_number: Some(episode_number),
            absolute_number: Some(episode_number),
            external_ids: vec![ExternalId {
                provider: ANILIST_PROVIDER.to_owned(),
                domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                value: format!("{media_id}:{episode_number}"),
                confidence: 1.0,
                source_plugin_id: PLUGIN_ID.to_owned(),
                globally_unique_episode_id: true,
                ..Default::default()
            }],
            ..Default::default()
        }),
        runtime_seconds,
        ..Default::default()
    }
}

pub(crate) fn parse_episode_number_from_title(title: &str) -> Option<u32> {
    let trimmed = title.trim();
    let rest = trimmed
        .strip_prefix("Episode ")
        .or_else(|| trimmed.strip_prefix("episode "))?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !rest[digits.len()..].starts_with(|ch: char| ch.is_whitespace() || ch == '-')
        && digits.len() != rest.len()
    {
        return None;
    }
    digits.parse().ok().filter(|n| *n > 0)
}

pub(crate) fn image_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let url = url::Url::parse(raw).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| raw.to_owned())
}

pub(crate) fn airing_timestamp(seconds: i64) -> Option<Timestamp> {
    (1..=253_402_300_799)
        .contains(&seconds)
        .then_some(Timestamp {
            seconds,
            nanos: 0,
            ..Default::default()
        })
}

pub(crate) fn fuzzy_date_to_timestamp(fuzzy: &FuzzyDate) -> Option<Timestamp> {
    let year = fuzzy.year.filter(|&y| y > 0)?;
    let month_num = fuzzy.month.filter(|&m| m > 0).unwrap_or(1);
    let day = fuzzy.day.filter(|&d| d > 0).unwrap_or(1);
    let month = Month::try_from(month_num).ok()?;
    let date = Date::from_calendar_date(year, month, day).ok()?;
    let dt = date.midnight().assume_utc();
    Some(Timestamp {
        seconds: dt.unix_timestamp(),
        nanos: 0,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_airings_and_missing_artwork_remain_optional() {
        let media = |format: &str, status: &str| {
            let node: AniListMediaNode = serde_json::from_value(serde_json::json!({
                "id": 90, "format": format, "status": status,
                "bannerImage": " ",
                "nextAiringEpisode": {"episode": 0, "airingAt": 1800000120}
            }))
            .unwrap();
            map_media_to_proto(&node)
        };
        let tv = media("TV", "RELEASING");
        assert_eq!(tv.next_airing_episode, None);
        assert_eq!(
            tv.next_airing_at.as_option().map(|at| at.seconds),
            Some(1800000120)
        );
        assert!(tv.backdrop_url.is_none());
        assert!(!media("TV", "FINISHED").next_airing_at.is_set());
        assert!(!media("MOVIE", "NOT_YET_RELEASED").next_airing_at.is_set());
        assert!(airing_timestamp(0).is_none());
        assert!(airing_timestamp(i64::MAX).is_none());
    }

    #[test]
    fn stills_require_a_regular_episode_number_and_an_image_url() {
        for title in [
            "Episode 0",
            "Episode 4.5",
            "Episode 4b",
            "Behind the scenes",
            "",
        ] {
            assert_eq!(parse_episode_number_from_title(title), None);
        }
        assert_eq!(
            parse_episode_number_from_title("episode 17 - Arrival"),
            Some(17)
        );
        for invalid in ["  ", "unknown", "file:///tmp/preview.jpg"] {
            assert!(image_url(invalid).is_none());
        }
    }
}
