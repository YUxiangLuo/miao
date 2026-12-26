mod apply;
mod bindings;
mod builder;
mod generate;
mod persist;
mod region;
mod warnings;

#[cfg(test)]
mod tests;

#[cfg(all(test, unix))]
pub use apply::apply_config_change;
pub(crate) use apply::refresh_subscriptions_scheduled;
pub(crate) use apply::validate_prepared_config;
pub use apply::{
    apply_disabled_nodes, apply_max_multiplier, apply_node_select, apply_route_mode,
    edit_subscriptions, install_prepared_runtime, refresh_subscriptions,
    refresh_subscriptions_foreground, ConfigMutationError, RefreshEffect, RefreshPolicy,
    RuntimeUpdate, SubSource,
};
pub use generate::{
    collect_manual_outbounds, fetch_sub_nodes_if_current, gen_config_from_nodes,
    known_rule_targets, publish_cached_rule_diagnostics, publish_generation_diagnostics,
    publish_runtime_multiplier_options, subscription_source_id, GenConfigOutcome, SubFetchRetry,
};
#[cfg(all(test, unix))]
pub use persist::{cache_compatibility, CacheCompatibility};
pub use persist::{
    has_config_cache, load_max_multiplier_preference, load_node_select_preference,
    load_volatile_config_at, mark_legacy_cache_used, persist_effective_node_select,
    read_sub_nodes_snapshot, save_config_cache, save_max_multiplier_preference,
    save_node_select_preference, save_scheduled_refresh, save_terminals, SubNodesReadModel,
};
pub(crate) use persist::{read_compatible_cache, restore_runtime_config_bytes, CachedRuntime};
#[cfg(test)]
pub use persist::{save_sub_nodes_snapshot, SubNodesSnapshot};
pub use region::runtime_config_matches_node_select;
pub use warnings::{
    ALL_SUBS_FAILED_KEEP_CACHE, ALL_SUBS_FAILED_RETRY, DATA_PLANE_RETRYING,
    REFRESH_FAILED_KEEP_CACHE, REFRESH_VALIDATION_FAILED, REGION_FALLBACK,
    STARTUP_VALIDATION_RETRY, SUBS_NO_USABLE_KEEP_CACHE, SUBS_REFRESHING_MANUAL,
    SUBS_RETRYING_SLOWLY, SUBS_WAITING_FOR_NODES,
};

#[cfg(all(test, unix))]
pub use apply::regenerate_preserving_service_state;

pub(crate) use apply::ConfigEdit;
pub(crate) use persist::{active_config_matches_manifest, write_file_atomic};
