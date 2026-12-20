//! Controlled catalog and recommendation records.
use serde_json::{Value, json};

pub(super) fn anime_movie_fixture() -> Value {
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

pub(super) fn anime_tv_fixture() -> Value {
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
