//! Standalone binary entrypoint for `suyori-plugin-metadata-anilist`.

#![forbid(unsafe_code)]

use std::env;
use std::net::SocketAddr;

use suyori_plugin_metadata_anilist::{AniListMetadataConfig, build_axum_router};
use suyori_plugin_sdk::bind_axum;
use tracing_subscriber::EnvFilter;

const DEFAULT_LISTEN_ADDR: &str = "0.0.0.0:8081";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .json()
        .init();

    let raw_addr =
        env::var("SUYORI_LISTEN_ADDR").unwrap_or_else(|_| DEFAULT_LISTEN_ADDR.to_owned());
    let addr: SocketAddr = raw_addr
        .parse()
        .map_err(|err| format!("invalid SUYORI_LISTEN_ADDR `{raw_addr}`: {err}"))?;

    let config = AniListMetadataConfig::from_env()?;
    let router = build_axum_router(config);

    let server = bind_axum(addr, router).await?;
    tracing::info!(address = %server.local_addr(), "AniList metadata service listening");
    server.serve_until_signal().await?;

    Ok(())
}
