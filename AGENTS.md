# Repository Instructions (`plugin-metadata-anilist`)

## Scope
Official Suyori metadata, catalog, and recommendation plugin (`AGPL-3.0-or-later`) implementing `suyori.plugin.v1.PluginService`, `MetadataPluginService`, `CatalogPluginService`, and `RecommendationPluginService` over ConnectRPC for AniList Anime entries.

## Architectural Rules
- Keep this plugin a thin protocol mediator translating AniList GraphQL queries into Suyori v1 contracts; metadata precedence, SmartViews, and canonical identity merging remain in `suyori-core`.
- Preserve strict 3-domain separation: every AniList anime entry — including theatrical anime movies (`ANIME_FORMAT_MOVIE`) — stays in `MEDIA_DOMAIN_ANIME`.
- Enforce `#![forbid(unsafe_code)]`, `#![warn(missing_docs)]`, and zero `.unwrap()` / `.expect()` in production library and binary code.
- Load optional access tokens strictly via `file://` secret files (`suyori_plugin_sdk::read_secret_file`) wrapped in `SecretString`; never log secrets.
- Use `rustls` and `time`; avoid OpenSSL and banned crates (`serde_yml`, `chrono`).
- Expose both `pub fn build_router(config: AniListMetadataConfig) -> Router` in `src/lib.rs` and a standalone binary in `src/main.rs`.

## Validation
Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace --locked`, and `cargo-deny check`, and sign commits (`git commit -S`).
