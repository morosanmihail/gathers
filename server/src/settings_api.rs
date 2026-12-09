use aide::axum::{
    ApiRouter,
    routing::{get, post},
};
use axum::{Json, extract::State, http::StatusCode};
use std::collections::BTreeMap;

use retrieval::{NamedRetrievalSystem as _, RetrievalSystem, RetrievalSystemTrait as _};
use schemars::JsonSchema;
use serde::Serialize;

use crate::{
    ErrorPayload, GathersState, PATH_ENV_VARS, RESTART, ServerConfig, demo_err, demo_mode,
    env_price_history, env_systems,
};

pub fn settings_routes() -> ApiRouter<GathersState> {
    ApiRouter::new()
        .api_route("/", get(get_settings).post(post_settings))
        .api_route("/restart", post(restart_server))
        .api_route("/env_overrides", get(get_env_overrides))
        .api_route("/price_sources", get(get_price_sources))
        .route("/backup", crate::backup_api::backup_route())
}

#[derive(Debug, Serialize, JsonSchema)]
struct RestartResponse {
    /// Always true: the server is shutting down to re-exec itself.
    restarting: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
struct EnvOverride {
    /// The `server.toml` key being overridden, e.g. `mtg_db_path`.
    field: String,
    /// The environment variable overriding it, e.g. `MTG_DB_PATH`.
    var: String,
    /// The variable's value, which the server uses instead of the config file's.
    value: String,
}

/// Lists the settings that environment variables override at startup. For
/// these, editing `server.toml` (or saving on the Settings page) has no
/// effect while the variable stays set.
async fn get_env_overrides() -> Result<Json<Vec<EnvOverride>>, (StatusCode, Json<ErrorPayload>)> {
    if demo_mode() {
        return Err(demo_err());
    }
    let mut overrides = Vec::new();
    // Only counts when something in it parses; otherwise the server ignores it.
    if env_systems(false).is_some()
        && let Ok(value) = std::env::var("GATHERS_SYSTEMS")
    {
        overrides.push(EnvOverride { field: "system".into(), var: "GATHERS_SYSTEMS".into(), value });
    }
    if env_price_history().is_some()
        && let Ok(value) = std::env::var("GATHERS_PRICE_HISTORY")
    {
        overrides.push(EnvOverride { field: "price_history_enabled".into(), var: "GATHERS_PRICE_HISTORY".into(), value });
    }
    for (field, var) in PATH_ENV_VARS {
        if let Ok(value) = std::env::var(var) {
            overrides.push(EnvOverride { field: (*field).into(), var: (*var).into(), value });
        }
    }
    Ok(Json(overrides))
}

#[derive(Debug, Serialize, JsonSchema, PartialEq)]
struct PriceSourceOption {
    /// What `ServerConfig::price_source_priority` names it by: the key its
    /// prices are listed under in `CardPrices::paper`, e.g. `cardmarket`.
    key: String,
    /// Ids of the price sources listing it, e.g. `mtgjson` or `tcgcsv`.
    sources: Vec<String>,
    /// Active systems it prices cards for (`NamedRetrievalSystem::name()`).
    systems: Vec<String>,
}

/// Every retailer the active systems' price sources can list cards under —
/// what `price_source_priority` can rank — sorted by key.
async fn get_price_sources(
    State(state): State<GathersState>,
) -> Result<Json<Vec<PriceSourceOption>>, (StatusCode, Json<ErrorPayload>)> {
    if demo_mode() {
        return Err(demo_err());
    }
    let systems = crate::collections::clone_retrieval_systems_by_name(&state).await;
    Ok(Json(price_source_options(systems.values())))
}

fn price_source_options<'a>(systems: impl IntoIterator<Item = &'a RetrievalSystem>) -> Vec<PriceSourceOption> {
    let mut options: BTreeMap<String, PriceSourceOption> = BTreeMap::new();
    for system in systems {
        for retailer in system.retailers() {
            let option = options.entry(retailer.key.clone()).or_insert_with(|| PriceSourceOption {
                key: retailer.key,
                sources: Vec::new(),
                systems: Vec::new(),
            });
            if !option.sources.contains(&retailer.source) {
                option.sources.push(retailer.source);
            }
            if !option.systems.iter().any(|s| s == system.name()) {
                option.systems.push(system.name().to_string());
            }
        }
    }
    options
        .into_values()
        .map(|mut o| {
            o.sources.sort();
            o.systems.sort();
            o
        })
        .collect()
}

/// Restarts the server in place (same binary, args and environment). The
/// response is sent before the process goes down; clients should then poll
/// until the server answers again.
async fn restart_server() -> Result<Json<RestartResponse>, (StatusCode, Json<ErrorPayload>)> {
    if demo_mode() {
        return Err(demo_err());
    }
    tracing::info!("Restart requested via settings API");
    RESTART.notify_waiters();
    Ok(Json(RestartResponse { restarting: true }))
}

async fn get_settings(
    State(state): State<GathersState>,
) -> Result<Json<ServerConfig>, (StatusCode, Json<ErrorPayload>)> {
    if demo_mode() {
        return Err(demo_err());
    }
    let ret = state.0.lock().await;
    let config_path = ret.config_path.clone();
    drop(ret);
    let content = std::fs::read_to_string(&config_path).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorPayload { error: format!("Failed to read config: {e}") }),
        )
    })?;
    let config: ServerConfig = toml::from_str(&content).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorPayload { error: format!("Failed to parse config: {e}") }),
        )
    })?;
    Ok(Json(config))
}

async fn post_settings(
    State(state): State<GathersState>,
    Json(new_config): Json<ServerConfig>,
) -> Result<Json<ServerConfig>, (StatusCode, Json<ErrorPayload>)> {
    if demo_mode() {
        return Err(demo_err());
    }
    new_config.validate().map_err(crate::bad_request)?;
    let ret = state.0.lock().await;
    let config_path = ret.config_path.clone();
    drop(ret);
    // If the current config can't be read, assume the worst.
    let restart_needed = std::fs::read_to_string(&config_path)
        .ok()
        .and_then(|content| toml::from_str::<ServerConfig>(&content).ok())
        .is_none_or(|old| old.restart_needed(&new_config));
    let toml_str = toml::to_string_pretty(&new_config).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorPayload { error: format!("Failed to serialize config: {e}") }),
        )
    })?;
    write_atomically(&config_path, &toml_str).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorPayload { error: format!("Failed to write config: {e}") }),
        )
    })?;
    let mut ret = state.0.lock().await;
    ret.pricing_enabled = new_config.pricing_enabled;
    ret.collections_enabled = new_config.collections_enabled;
    ret.preferred_currency = new_config.preferred_currency.clone();
    ret.price_source_priority = new_config.price_source_priority.clone();
    ret.restart_required |= restart_needed;
    drop(ret);
    Ok(Json(new_config))
}

/// Writes via a temp file in the same directory and a rename, so a crash or
/// full disk mid-write can't leave a truncated config the server then fails
/// to start with.
fn write_atomically(path: &std::path::Path, contents: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn price_source_options_list_each_retailer_once_with_its_systems() {
        let mtg = RetrievalSystem::MagicSQLiteRetrievalSystem(
            retrieval::MagicSQLiteRetrievalSystem::new(Some("../data/testPrintings.db".into()), None).unwrap(),
        );
        let pokemon = RetrievalSystem::PokemonSQLiteRetrievalSystem(
            retrieval::PokemonSQLiteRetrievalSystem::new(Some("../data/pokemon.db".into()), None).unwrap(),
        );

        let options = price_source_options([&mtg, &pokemon]);
        let keys: Vec<&str> = options.iter().map(|o| o.key.as_str()).collect();
        assert_eq!(keys, ["cardkingdom", "cardmarket", "cardsphere", "manapool", "tcgplayer"]);
        let tcgplayer = options.iter().find(|o| o.key == "tcgplayer").unwrap();
        assert_eq!(tcgplayer.sources, ["mtgjson", "tcgcsv"]);
        assert_eq!(tcgplayer.systems, ["MagicSQLite", "PokemonSQLite"]);
        let cardmarket = options.iter().find(|o| o.key == "cardmarket").unwrap();
        assert_eq!(cardmarket.systems, ["MagicSQLite"]);
    }
}
