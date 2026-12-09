mod http;
pub mod mirror;
pub mod prices;
mod systems;

use std::collections::HashMap;

use enum_dispatch::enum_dispatch;
use models::{CardID, CardPrices, CollectorNumber, SetCode, filters::UniqueMode};
pub use http::DownloadProgress;
pub use prices::{
    MtgJsonPriceSource, PriceSource, PriceSourceTrait, RetailerInfo, TcgCsvPriceSource,
};
pub use systems::plugin::{
    PluginCard, PluginInfo, PluginRetrievalSystem, PluginSearchFilters, PluginSearchRequest,
    PluginUpdateResponse,
};
pub use systems::pokemon::{POKEMON_PRICES_FILE, PokemonSQLiteRetrievalSystem, download_pokemon_prices};
pub use systems::riftsqlite::{RIFTBOUND_PRICES_FILE, RiftboundSQLiteRetrievalSystem, download_riftbound_prices};
pub use systems::scryfall::ScryfallRetrievalSystem;
pub use systems::sqlite::{MagicSQLiteRetrievalSystem, download_mtg_db, download_prices};

#[enum_dispatch]
#[derive(Debug, Clone)]
pub enum RetrievalSystem {
    ScryfallRetrievalSystem,
    MagicSQLiteRetrievalSystem,
    RiftboundSQLiteRetrievalSystem,
    PokemonSQLiteRetrievalSystem,
}

/// Picks the `UniqueMode` a search should run with: the one named by
/// `requested` (`None` or empty means the system default, its first mode).
/// `Ok(None)` when the system offers no modes at all, in which case
/// `requested` is ignored; an id the system doesn't offer is an error naming
/// the ones it does.
pub fn resolve_unique_mode<'a>(
    modes: &'a [UniqueMode],
    requested: Option<&str>,
) -> eyre::Result<Option<&'a UniqueMode>> {
    let Some(default) = modes.first() else {
        return Ok(None);
    };
    match requested.map(str::trim).filter(|r| !r.is_empty()) {
        None => Ok(Some(default)),
        Some(id) => modes.iter().find(|m| m.id == id).map(Some).ok_or_else(|| {
            eyre::eyre!(
                "Unsupported unique mode '{id}' (supported: {})",
                modes.iter().map(|m| m.id.as_str()).collect::<Vec<_>>().join(", ")
            )
        }),
    }
}

#[enum_dispatch(RetrievalSystem)]
#[allow(async_fn_in_trait)]
pub trait RetrievalSystemTrait {
    /// The ways this system can collapse results that share a card, selected
    /// with `CardSearchFilters::unique`. The first is the default. Empty
    /// (the default) means the system has one fixed behaviour and ignores
    /// `unique`, so there is nothing for a client to toggle.
    fn unique_modes(&self) -> Vec<UniqueMode> {
        Vec::new()
    }

    async fn search_cards(
        &self,
        filters: models::filters::CardSearchFilters,
        skip: Option<usize>,
        limit: Option<usize>,
    ) -> eyre::Result<Vec<models::Card>>;

    async fn get_cards_by_ids(
        &self,
        ids: Vec<String>,
    ) -> eyre::Result<HashMap<String, models::Card>>;

    async fn get_sets(&self) -> eyre::Result<Vec<models::Set>>;

    /// Every card type a search's `any_types` can usefully filter by, sorted.
    async fn get_card_types(&self) -> eyre::Result<Vec<String>>;

    /// Every finish a search's `finishes` can filter by, by display name. Empty (the default)
    /// when the system has no finish data to filter on.
    async fn get_finishes(&self) -> eyre::Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// Everything a search can be narrowed by, in one call.
    async fn get_meta(&self) -> eyre::Result<models::SystemMeta> {
        let (sets, card_types, finishes) =
            tokio::join!(self.get_sets(), self.get_card_types(), self.get_finishes());
        Ok(models::SystemMeta {
            sets: sets?,
            card_types: card_types?,
            finishes: finishes?,
            unique_modes: self.unique_modes(),
        })
    }

    /// Returns a single uniformly-random card from this system's catalog, or
    /// `None` if the catalog is empty.
    async fn get_random_card(&self) -> eyre::Result<Option<models::Card>>;

    async fn bulk_search_cards(
        &self,
        cards: Vec<(SetCode, CollectorNumber)>,
    ) -> eyre::Result<Vec<(SetCode, CollectorNumber, CardID)>>;
    async fn update_backend(&self) -> eyre::Result<bool>;

    /// Where this system's prices come from, in order: when two sources
    /// list a card under the same retailer, the first one's prices are used.
    /// Empty (the default) for a system without prices.
    fn price_sources(&self) -> &[PriceSource] {
        &[]
    }

    /// Every retailer this system's sources can list cards under, in source
    /// order, each once.
    fn retailers(&self) -> Vec<RetailerInfo> {
        let mut seen = std::collections::HashSet::new();
        self.price_sources()
            .iter()
            .flat_map(|source| {
                let id = source.id().to_string();
                source.retailers().into_iter().map(move |key| RetailerInfo { key, source: id.clone() })
            })
            .filter(|r| seen.insert(r.key.clone()))
            .collect()
    }

    async fn get_card_prices(&self, uuid: &str) -> eyre::Result<Option<CardPrices>> {
        Ok(self.get_bulk_card_prices(vec![uuid.to_string()]).await?.remove(uuid))
    }

    /// Prices of each of `uuids` that any source has, every source's
    /// retailers merged into one `CardPrices`.
    async fn get_bulk_card_prices(
        &self,
        uuids: Vec<String>,
    ) -> eyre::Result<HashMap<String, CardPrices>> {
        let mut merged = HashMap::new();
        if uuids.is_empty() {
            return Ok(merged);
        }
        for source in self.price_sources() {
            prices::merge_prices(&mut merged, source.get_bulk_card_prices(&uuids).await?);
        }
        Ok(merged)
    }

    /// Updates every price source. `true` when any of them updated; a source
    /// failing doesn't stop the others, and is only an error when none
    /// updated.
    async fn update_prices(&self) -> eyre::Result<bool> {
        let mut updated = false;
        let mut first_error = None;
        for source in self.price_sources() {
            match source.update().await {
                Ok(u) => updated |= u,
                Err(e) => {
                    tracing::warn!(source = source.id(), error = %e, "Price source update failed");
                    first_error.get_or_insert(e);
                }
            }
        }
        match first_error {
            Some(e) if !updated => Err(e),
            _ => Ok(updated),
        }
    }

    /// Forgets anything read from the price databases, so the next lookup
    /// reads whatever is at their paths now. `update_prices` does this for
    /// the instance it was called on (and its clones), but not for an
    /// instance created separately, e.g. by reloading the system.
    async fn reset_prices(&self) {
        for source in self.price_sources() {
            source.reset().await;
        }
    }
}

#[enum_dispatch(RetrievalSystem)]
pub trait NamedRetrievalSystem {
    fn name(&self) -> &str;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modes() -> Vec<UniqueMode> {
        vec![
            UniqueMode::new("prints", "Prints", ""),
            UniqueMode::new("cards", "Cards", ""),
        ]
    }

    #[test]
    fn test_resolve_unique_mode_defaults_to_the_first_mode() {
        let modes = modes();
        for requested in [None, Some(""), Some("  ")] {
            let mode = resolve_unique_mode(&modes, requested).unwrap().unwrap();
            assert_eq!(mode.id, "prints");
        }
    }

    #[test]
    fn test_resolve_unique_mode_finds_a_requested_mode() {
        let modes = modes();
        let mode = resolve_unique_mode(&modes, Some("cards")).unwrap().unwrap();
        assert_eq!(mode.id, "cards");
    }

    #[test]
    fn test_resolve_unique_mode_rejects_an_unknown_mode_naming_the_valid_ones() {
        let err = resolve_unique_mode(&modes(), Some("art")).unwrap_err().to_string();
        assert!(err.contains("'art'") && err.contains("prints, cards"), "{err}");
    }

    #[test]
    fn test_resolve_unique_mode_ignores_the_request_when_a_system_has_no_modes() {
        assert!(resolve_unique_mode(&[], Some("cards")).unwrap().is_none());
        assert!(resolve_unique_mode(&[], None).unwrap().is_none());
    }
}
