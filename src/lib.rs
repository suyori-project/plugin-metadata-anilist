//! Official Suyori AniList metadata, catalog, and recommendation plugin.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod anilist;
pub mod config;
pub mod service;

use std::sync::Arc;

use suyori_contracts::connectrpc::Router;
use suyori_contracts::suyori::plugin::v1::{
    CatalogPluginServiceExt, MetadataPluginServiceExt, RecommendationPluginServiceExt,
};
use suyori_plugin_sdk::PluginServer;

pub use config::{AniListMetadataConfig, AniListMetadataConfigError};
pub use service::{
    AniListMetadataPlugin, CATALOG_SEASONAL_POPULAR, CATALOG_TOP_RATED, CATALOG_TRENDING_ANIME,
    PLUGIN_ID, PLUGIN_LICENSE_SPDX, PLUGIN_NAME,
};

/// Assemble a ConnectRPC [`Router`] exposing `PluginService`, `MetadataPluginService`,
/// `CatalogPluginService`, and `RecommendationPluginService`.
///
/// Suitable for mounting in-process inside `plugin-runner` or testing in memory.
pub fn build_router(config: AniListMetadataConfig) -> Router {
    let plugin = AniListMetadataPlugin::new(config);
    let shared = Arc::new(plugin.clone());
    PluginServer::with_lifecycle(plugin)
        .register(|router| {
            let router = MetadataPluginServiceExt::register(Arc::clone(&shared), router);
            let router = CatalogPluginServiceExt::register(Arc::clone(&shared), router);
            RecommendationPluginServiceExt::register(shared, router)
        })
        .into_router()
}
