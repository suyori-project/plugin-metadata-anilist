//! Official Suyori AniList metadata, catalog, and recommendation plugin.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod catalog;
pub mod client;
pub mod config;
pub mod graphql;
pub mod mapper;
pub mod rate_limit;
pub mod recommendations;
mod rpc;
pub mod service;

use std::sync::Arc;

use suyori_contracts::connectrpc::Router;
use suyori_contracts::suyori::plugin::v1::{
    CatalogPluginServiceExt, MetadataPluginServiceExt, RecommendationPluginServiceExt,
};
use suyori_plugin_sdk::PluginServer;

pub use catalog::{CATALOG_SEASONAL_POPULAR, CATALOG_TOP_RATED, CATALOG_TRENDING_ANIME};
pub use config::{AniListMetadataConfig, AniListMetadataConfigError};
pub use service::{AniListMetadataPlugin, PLUGIN_ID, PLUGIN_LICENSE_SPDX, PLUGIN_NAME};

fn build_server(config: AniListMetadataConfig) -> PluginServer {
    let plugin = AniListMetadataPlugin::new(config);
    let shared = Arc::new(plugin.clone());
    PluginServer::with_lifecycle(plugin).register(|router| {
        let router = MetadataPluginServiceExt::register(Arc::clone(&shared), router);
        let router = CatalogPluginServiceExt::register(Arc::clone(&shared), router);
        RecommendationPluginServiceExt::register(shared, router)
    })
}

/// Assemble a ConnectRPC [`Router`] exposing `PluginService`, `MetadataPluginService`,
/// `CatalogPluginService`, and `RecommendationPluginService`.
///
/// Suitable for in-memory conformance testing.
pub fn build_router(config: AniListMetadataConfig) -> Router {
    build_server(config).into_router()
}

/// Assemble an [`suyori_plugin_sdk::axum::Router`] serving `GET /healthz` and all registered
/// ConnectRPC procedures for standalone serving or mounting inside `plugin-runner`.
pub fn build_axum_router(config: AniListMetadataConfig) -> suyori_plugin_sdk::axum::Router {
    build_server(config).into_axum_router()
}
