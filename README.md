# Suyori AniList Metadata, Catalog & Recommendation Plugin

Official AniList metadata, discovery catalog, and recommendation plugin for [Suyori](https://github.com/suyori-project), licensed under `AGPL-3.0-or-later`.

`suyori-plugin-metadata-anilist` bridges AniList's GraphQL API to Suyori's `MetadataPluginService`, `CatalogPluginService`, and `RecommendationPluginService` ConnectRPC contracts for the `Anime` domain.

## Capabilities

- **Anime Metadata & Directed Relations**: Fetches localized titles (`en`, `ja-Latn`, `ja`), synopses, formats (`TV`, `MOVIE`, `OVA`, `ONA`, `SPECIAL`, `MUSIC`), release statuses, genres, tags, studios, community scores, poster/banner artwork, episodes, and directed franchise relations (`PREQUEL`, `SEQUEL`, `SIDE_STORY`, `SPIN_OFF`, `ADAPTATION`, `PARENT`, `SUMMARY`, `ALTERNATIVE`). Theatrical anime movies remain strictly in `MEDIA_DOMAIN_ANIME` with `ANIME_FORMAT_MOVIE`.
- **Discovery Catalogs**: Exposes `anilist_trending_anime`, `anilist_seasonal_popular`, and `anilist_top_rated` with optional filtering by season, year, genre, format, and adult flag.
- **Seeded Recommendations**: Queries AniList `Media.recommendations` seeded from profile watch history entries.
- **Live Rate-Limit Reporting**: Exposes AniList's `X-RateLimit-Limit` and `X-RateLimit-Remaining` headers through `GetRateLimitStatus`.

## Airing dates and artwork

Single, batch and search results include the banner as preferred landscape artwork and the next scheduled episode when AniList reports them. The plugin pages through the airing schedule in groups of 50. It matches streaming thumbnails by episode number, so missing numbers leave gaps in the artwork. An episode can have a still without a known air date. Timestamps are UTC and include scheduled future airings.

## Configuration

| Environment Variable | Required | Description |
| --- | --- | --- |
| `SUYORI_LISTEN_ADDR` | No | Listen address (default `0.0.0.0:8081`) |
| `ANILIST_GRAPHQL_URL` | No | AniList GraphQL endpoint (default `https://graphql.anilist.co`) |
| `ANILIST_ACCESS_TOKEN_FILE` | No | Optional `file://` path to an AniList bearer token |
| `ANILIST_TIMEOUT_MS` | No | Outbound HTTP request timeout in milliseconds (default `10000`) |

## Documentation & Contracts

- Operator setup and deployment guides: [`suyori-project/docs`](https://github.com/suyori-project/docs)
- Wire contracts (`MetadataPluginService`, `CatalogPluginService`, `RecommendationPluginService`): [`suyori-project/contracts`](https://github.com/suyori-project/contracts)

## Building and Testing

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo deny check
docker build -t local/anilist-metadata:verify .
python3 tests/container.py local/anilist-metadata:verify
```
