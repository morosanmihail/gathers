use std::collections::HashMap;

use aide::axum::{
    ApiRouter,
    routing::{delete, get, post},
};
use axum::extract::Multipart;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::{
    Json,
    extract::{Path, Query, State},
};
use chrono::{DateTime, Utc};
use models::Card;
use persistence::{CollectionCardsParams, PersistenceSystem, PersistenceSystemTrait, UpdateEntryResult};
use retrieval::{NamedRetrievalSystem as _, RetrievalSystem, RetrievalSystemTrait};

use crate::{
    ApiError, ErrorPayload, GathersState, demo_mode, demo_err, find_plugin, plugin_provider,
    collections::collections_models::{
        APICardSearchFilters, APICollectionSortField, APISortField, APISortOrder,
        AdjustWantQuantityRequest, CardIdentInner, CardToAdd,
        CollectionAddResponse, CollectionCard, CollectionCardsQuery, CollectionRemoveResponse,
        CollectionAllPurchaseHistoryResponse, CollectionListEntry, CollectionPurchaseHistoryEntry,
        CollectionRemoveQuery,
        CollectionKindChange, CollectionRenameRequest, CollectionValueBreakdown,
        CollectionsSearchQuery, PriceHistoryResponse, PublicCollectionPage,
        PurchaseHistoryResponse, ResultCard, ResultCardInner,
        ShareLinkResponse, ShareLinkRevokeResponse,
    },
};
use models::CardTrait as _;
pub mod collections_models;
mod value;

use crate::collections::collections_models::Collection;

/// Unit prices for a card from a single retailer, so normal/foil always share
/// one currency.
#[derive(Debug, Clone, PartialEq)]
struct UnitPrices {
    normal: f64,
    foil: f64,
    currency: String,
}

/// How the server picks the retailer a card is valued at (see
/// `preferred_retailer`).
#[derive(Debug, Clone, Default)]
pub(crate) struct PricePreference {
    /// `ServerConfig::preferred_currency`.
    pub currency: String,
    /// `ServerConfig::price_source_priority`: retailers to try first, best first.
    pub priority: Vec<String>,
}

impl PricePreference {
    pub(crate) async fn current(state: &GathersState) -> Self {
        let guard = state.0.lock().await;
        Self {
            currency: guard.preferred_currency.clone(),
            priority: guard.price_source_priority.clone(),
        }
    }
}

/// Retailer whose prices a card is valued at: the first retailer in
/// `pref.priority` (compared ignoring case) that lists the card; when none
/// does, "raw" (Pokemon), else — among retailers listing it in
/// `pref.currency`, or all of them when none do — cardmarket, else the one
/// with the cheapest listing (ties broken by name, so the choice never
/// depends on HashMap order). Mirrored by `preferredRetailer` in the webui so
/// list prices match collection totals.
fn preferred_retailer<'a>(
    prices: &'a models::CardPrices,
    pref: &PricePreference,
) -> Option<(&'a String, &'a models::RetailerPrices)> {
    let listed: Vec<(&String, &models::RetailerPrices)> = prices
        .paper
        .iter()
        .filter(|(_, rp)| rp.normal.is_some() || rp.foil.is_some())
        .collect();
    let preferred = pref.priority.iter().find_map(|wanted| {
        listed
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(wanted))
            // An exact match wins should two keys differ only by case.
            .min_by_key(|(k, _)| *k != wanted)
            .copied()
    });
    if preferred.is_some() {
        return preferred;
    }
    if let Some(raw) = prices.paper.get_key_value("raw") {
        return Some(raw);
    }
    let cheapest = |rp: &models::RetailerPrices| {
        rp.normal.into_iter().chain(rp.foil).fold(f64::INFINITY, f64::min)
    };
    let in_preferred: Vec<_> = listed
        .iter()
        .copied()
        .filter(|(_, rp)| rp.currency == pref.currency)
        .collect();
    let candidates = if in_preferred.is_empty() { listed } else { in_preferred };
    candidates
        .iter()
        .find(|(k, _)| k.to_lowercase() == "cardmarket")
        .or_else(|| {
            candidates
                .iter()
                .min_by(|(ka, a), (kb, b)| cheapest(a).total_cmp(&cheapest(b)).then_with(|| ka.cmp(kb)))
        })
        .copied()
}

fn preferred_unit_prices(prices: &models::CardPrices, pref: &PricePreference) -> Option<UnitPrices> {
    let (_, rp) = preferred_retailer(prices, pref)?;
    Some(UnitPrices {
        normal: rp.normal.or(rp.foil).unwrap_or(0.0),
        foil: rp.foil.or(rp.normal).unwrap_or(0.0),
        currency: rp.currency.clone(),
    })
}

#[derive(Default)]
struct CurrencyAccumulator {
    total_value: f64,
    profit: f64,
    untracked_value: f64,
    wanted_value: f64,
    priced_count: usize,
}

/// Pure computation of a collection's value breakdown, given already-resolved
/// unit prices per card uuid. Kept free of I/O so it can be unit tested
/// without a live retrieval system or database.
///
/// Totals are summed per currency: each card is priced from exactly one
/// retailer (see `preferred_unit_prices`), so it counts toward exactly one
/// currency total. Recorded purchase prices carry no currency and are assumed
/// to be in the card's price currency when computing profit.
///
/// `cards` is a flat list of (uuid, finish) rows now (see
/// `models::CollectionCard::finish`), so `total_count`/`priced_count` count
/// rows, not distinct cards — a card owned in two finishes (e.g. nonfoil +
/// foil) contributes two rows. `purchase_totals` is keyed the same way:
/// `(card_uuid, finish)`.
fn compute_value_breakdown(
    cards: &[models::CollectionCard],
    unit_prices: &HashMap<String, UnitPrices>,
    purchase_totals: &HashMap<(String, String), Vec<persistence::PurchaseSummary>>,
) -> collections_models::CollectionValueBreakdown {
    // Wanted-only entries (nothing owned yet) aren't part of the collection's
    // owned value — exclude them so price totals and the priced/total ratio
    // only ever reflect quantities actually owned.
    //
    // Counts are per *entry* (one row per finish), matching the "N entries"
    // figure the collection page shows above this breakdown; `priced_count` is
    // counted the same way so priced/total stays a self-consistent ratio.
    let total_count = cards.iter().filter(|c| c.quantity > 0).count();

    let mut by_currency: HashMap<String, CurrencyAccumulator> = HashMap::new();

    for card in cards {
        let Some(unit) = unit_prices.get(&card.uuid) else { continue };
        // Pricing only distinguishes normal/foil (see `models::CardPrices`)
        // — any other finish is priced as "normal" for lack of anything
        // better, same as an unpriced card would fall back to 0.
        let unit_price = if card.finish == "foil" { unit.foil } else { unit.normal };

        // Priced at the row's own finish: a collection only tracks wants on the "" (default)
        // row, so that's the normal price there, but a deck can want a foil copy specifically.
        if card.want_quantity > 0 && unit_price > 0.0 {
            by_currency.entry(unit.currency.clone()).or_default().wanted_value +=
                unit_price * card.want_quantity as f64;
        }

        if card.quantity <= 0 {
            continue;
        }

        let current = unit_price * card.quantity as f64;
        if current <= 0.0 {
            continue;
        }
        let acc = by_currency.entry(unit.currency.clone()).or_default();
        acc.total_value += current;
        acc.priced_count += 1;

        let summaries = purchase_totals
            .get(&(card.uuid.clone(), card.finish.clone()))
            .map(Vec::as_slice)
            .unwrap_or_default();
        let recorded: i32 = summaries.iter().map(|s| s.quantity).fold(0, i32::saturating_add);
        let paid = recorded.min(card.quantity);
        // Only `paid` of the `recorded` copies are still owned; scale each
        // currency's cost down proportionally.
        let owned_share = if recorded > 0 { paid as f64 / recorded as f64 } else { 0.0 };

        acc.profit += unit_price * paid as f64;
        acc.untracked_value += unit_price * (card.quantity - paid).max(0) as f64;
        // Cost is booked in the currency it was paid in. Without exchange
        // rates the server can't net it against a value in another currency,
        // so per-currency profits may be partial, but their converted sum is
        // the true profit.
        for summary in summaries {
            by_currency.entry(summary.currency.clone()).or_default().profit -=
                summary.total_paid * owned_share;
        }
    }

    // Non-finite totals (from absurd recorded prices) would serialize as null.
    let round2 = |v: f64| if v.is_finite() { (v * 100.0).round() / 100.0 } else { 0.0 };
    let priced_count = by_currency.values().map(|a| a.priced_count).sum();
    let mut currencies: Vec<collections_models::CurrencyValue> = by_currency
        .into_iter()
        .map(|(currency, acc)| collections_models::CurrencyValue {
            currency,
            total_value: round2(acc.total_value),
            profit: round2(acc.profit),
            untracked_value: round2(acc.untracked_value),
            wanted_value: round2(acc.wanted_value),
            priced_count: acc.priced_count,
        })
        .collect();
    // Largest total first, so the "main" currency leads.
    currencies.sort_by(|a, b| {
        b.total_value
            .total_cmp(&a.total_value)
            .then_with(|| a.currency.cmp(&b.currency))
    });
    collections_models::CollectionValueBreakdown {
        currencies,
        priced_count,
        total_count,
    }
}

/// A collection's cards along with what's needed to value them.
struct CollectionPricing {
    /// Every row, wanted-only ones included.
    cards: Vec<models::CollectionCard>,
    /// Current unit prices, keyed by card uuid, for cards that have any.
    unit_prices: HashMap<String, UnitPrices>,
    /// Retailer each card in `unit_prices` is valued at (see
    /// `preferred_retailer`), keyed by card uuid.
    retailers: HashMap<String, String>,
    purchase_totals: HashMap<(String, String), Vec<persistence::PurchaseSummary>>,
}

/// Loads a collection's cards, their current prices and its purchase totals.
async fn load_collection_pricing(state: &GathersState, collection_id: &str) -> Result<CollectionPricing, ApiError> {
    let enabled_plugins = enabled_plugin_providers(state).await;

    let storage = state.1.lock().await.storage.clone();
    let collection_id = collection_id.to_string();
    let cards = storage
        .get_cards_in_collection_paginated(
            &collection_id,
            CollectionCardsParams {
                offset: 0,
                limit: 100_000,
                sort_by: None,
                sort_order: None,
                provider: None,
                providers: vec![],
                enabled_plugin_providers: Some(enabled_plugins),
            },
        )
        .await
        .map_err(|e| (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorPayload { error: format!("Failed to get cards. {e}") }),
        ))?;

    let purchase_totals = storage
        .get_collection_purchase_totals(&collection_id)
        .await
        .map_err(|e| (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorPayload { error: format!("Failed to get purchase history. {e}") }),
        ))?;

    // Wanted-only entries (nothing owned yet) are kept here too, so their
    // wishlist price is still fetched.
    let mut ids_by_provider: HashMap<String, Vec<String>> = HashMap::new();
    for card in &cards {
        ids_by_provider.entry(card.provider.clone()).or_default().push(card.uuid.clone());
    }
    let (unit_prices, retailers) = lookup_unit_prices(state, ids_by_provider).await;

    Ok(CollectionPricing { cards, unit_prices, retailers, purchase_totals })
}

/// A deck's value, broken down the same way as a collection's.
///
/// A deck's rows are split by board as well as finish, so they're folded into one row per
/// `(uuid, finish)` first: the same card on two boards is that many more copies, and the counts
/// then line up with a collection holding the same cards.
///
/// `wanted_value` means something different from a collection's. There a want is a wishlist,
/// independent of what's owned; in a deck it's the target the owned copies count towards, so
/// only the shortfall is priced: wanting four and having three is three copies of value and one
/// still to buy to complete the deck. The shortfall is taken per row, before folding, as the
/// deck view's "N to find" is: spare copies on the sideboard don't fill a gap in the mainboard.
///
/// A deck has no purchase history of its own (it stays with the collection the copies were bought
/// into), so profit says nothing useful here.
///
/// Rows from a plugin that's since been disabled are left out, as `load_collection_pricing`
/// leaves them out of a collection: they can't be priced, and the client doesn't list them.
pub(crate) async fn deck_value_breakdown(
    state: &GathersState,
    deck_cards: Vec<models::DeckCard>,
) -> collections_models::CollectionValueBreakdown {
    let enabled_plugins = enabled_plugin_providers(state).await;
    let mut folded: HashMap<(String, String), models::CollectionCard> = HashMap::new();
    for row in deck_cards {
        if row.provider.starts_with("plugin-") && !enabled_plugins.contains(&row.provider) {
            continue;
        }
        let card = folded
            .entry((row.uuid.clone(), row.finish.clone()))
            .or_insert_with(|| models::CollectionCard {
                uuid: row.uuid,
                finish: row.finish,
                quantity: 0,
                want_quantity: 0,
                time_added: row.time_added,
                collection: row.deck,
                provider: row.provider,
            });
        card.quantity = card.quantity.saturating_add(row.quantity);
        card.want_quantity = card
            .want_quantity
            .saturating_add((row.want_quantity - row.quantity).max(0));
    }
    let cards: Vec<_> = folded.into_values().collect();

    let mut ids_by_provider: HashMap<String, Vec<String>> = HashMap::new();
    for card in &cards {
        ids_by_provider.entry(card.provider.clone()).or_default().push(card.uuid.clone());
    }
    let (unit_prices, _) = lookup_unit_prices(state, ids_by_provider).await;

    compute_value_breakdown(&cards, &unit_prices, &HashMap::new())
}

/// Current unit prices of the cards in `ids_by_provider`, and the retailer
/// each is valued at (see `preferred_retailer`), both keyed by card uuid.
/// Cards without prices, or whose provider has none, are left out.
async fn lookup_unit_prices(
    state: &GathersState,
    ids_by_provider: HashMap<String, Vec<String>>,
) -> (HashMap<String, UnitPrices>, HashMap<String, String>) {
    let retrieval_systems = clone_retrieval_systems_by_name(state).await;
    let pref = PricePreference::current(state).await;
    let mut unit_prices = HashMap::new();
    let mut retailers = HashMap::new();
    for (provider, mut ids) in ids_by_provider {
        let Some(retrieval) = retrieval_systems.get(&provider) else { continue };
        ids.sort();
        ids.dedup();
        let Ok(prices_map) = retrieval.get_bulk_card_prices(ids).await else { continue };
        for (uuid, prices) in &prices_map {
            if let Some((retailer, _)) = preferred_retailer(prices, &pref)
                && let Some(unit) = preferred_unit_prices(prices, &pref)
            {
                retailers.insert(uuid.clone(), retailer.clone());
                unit_prices.insert(uuid.clone(), unit);
            }
        }
    }
    (unit_prices, retailers)
}

/// Returns all configured retrieval systems, cloned out of the state lock,
/// keyed by their provider name.
pub(crate) async fn clone_retrieval_systems_by_name(state: &GathersState) -> HashMap<String, RetrievalSystem> {
    let guard = state.0.lock().await;
    [
        guard.mtg.clone(),
        guard.riftbound.clone(),
        guard.pokemon.clone(),
    ]
    .into_iter()
    .flatten()
    .map(|s| (s.name().to_string(), s))
    .collect()
}

/// Providers of the plugins that are currently enabled. `RetrievalState::plugins`
/// only ever holds enabled plugins, so any `plugin-*` collection row whose
/// provider isn't in this list belongs to a disabled (or since-removed)
/// plugin. Pass it to the collection queries so those rows are skipped
/// instead of showing up as blank entries that can't be hydrated.
async fn enabled_plugin_providers(state: &GathersState) -> Vec<String> {
    state.0.lock().await.plugins.keys().map(|name| plugin_provider(name)).collect()
}

async fn clone_plugins_by_name(state: &GathersState) -> HashMap<String, retrieval::PluginRetrievalSystem> {
    state.0.lock().await.plugins.clone()
}

/// Checks whether `provider` (a real system's name, or `plugin-{name}`)
/// actually has `card_id`. Used both to trust-but-verify a client-supplied
/// provider and, when none is given, as part of the probe-everything
/// fallback below.
async fn provider_has_card(
    systems: &HashMap<String, RetrievalSystem>,
    plugins: &HashMap<String, retrieval::PluginRetrievalSystem>,
    provider: &str,
    card_id: &str,
) -> bool {
    let ids = vec![card_id.to_string()];
    if let Some(name) = provider.strip_prefix("plugin-") {
        let Some(plugin) = find_plugin(plugins, name) else {
            return false;
        };
        matches!(plugin.cards_by_ids(ids).await, Ok(found) if !found.is_empty())
    } else {
        let Some(system) = systems.get(provider) else {
            return false;
        };
        matches!(system.get_cards_by_ids(ids).await, Ok(found) if !found.is_empty())
    }
}

/// Determines which configured system or plugin owns `card_id`.
///
/// A client that knows the provider (the search UI always does — it's
/// whichever tab is active) should send it via `explicit`; it's verified
/// against that provider specifically rather than trusted blindly. Without
/// one — an older client, or a caller that genuinely doesn't know — this
/// falls back to probing every configured system and plugin in turn and
/// taking the first match, which is only correct when ids are unique
/// across all of them (two plugins both minting an id like `book-1` would
/// otherwise let the wrong one "win" the card).
pub(crate) async fn resolve_provider(state: &GathersState, card_id: &str, explicit: Option<&str>) -> String {
    let systems = clone_retrieval_systems_by_name(state).await;
    let plugins = clone_plugins_by_name(state).await;

    if let Some(explicit) = explicit.filter(|p| !p.is_empty())
        && provider_has_card(&systems, &plugins, explicit, card_id).await
    {
        // Plugin providers are stored lowercase whatever case the client sent.
        return match explicit.strip_prefix("plugin-") {
            Some(name) => plugin_provider(name),
            None => explicit.to_string(),
        };
    }

    for (name, system) in &systems {
        if let Ok(found) = system.get_cards_by_ids(vec![card_id.to_string()]).await
            && !found.is_empty()
        {
            return name.clone();
        }
    }
    for (name, plugin) in &plugins {
        if let Ok(found) = plugin.cards_by_ids(vec![card_id.to_string()]).await
            && !found.is_empty()
        {
            return plugin_provider(name);
        }
    }
    String::new()
}

/// A stored collection entry's provider is either a real system's
/// `NamedRetrievalSystem::name()`, or `plugin-{name}` for a third-party
/// plugin — see `cards_add`. This is the corresponding hydrated card data,
/// used everywhere collections needs to display/filter/sort by card detail
/// (`models::Card` can't represent a plugin card — see
/// `retrieval::systems::plugin`'s module doc for why).
#[allow(clippy::large_enum_variant)]
enum AnyCollectible {
    Known(Card),
    Plugin(retrieval::PluginCard),
}

/// Fetches card detail for every uuid in `by_provider`, dispatching each
/// provider group to the matching real system or, for a `plugin-{name}`
/// provider, to that plugin. Providers that don't resolve to anything
/// configured are silently skipped, same as the pre-plugin behavior for an
/// unrecognized provider.
async fn hydrate_collectibles(
    state: &GathersState,
    by_provider: &HashMap<String, Vec<String>>,
) -> HashMap<String, AnyCollectible> {
    let retrieval_systems = clone_retrieval_systems_by_name(state).await;
    let plugins = clone_plugins_by_name(state).await;
    let mut out = HashMap::new();
    for (provider, ids) in by_provider {
        if let Some(name) = provider.strip_prefix("plugin-") {
            if let Some(plugin) = find_plugin(&plugins, name)
                && let Ok(data) = plugin.cards_by_ids(ids.clone()).await
            {
                out.extend(data.into_iter().map(|(k, v)| (k, AnyCollectible::Plugin(v))));
            }
        } else if let Some(retrieval) = retrieval_systems.get(provider)
            && let Ok(data) = retrieval.get_cards_by_ids(ids.clone()).await
        {
            out.extend(data.into_iter().map(|(k, v)| (k, AnyCollectible::Known(v))));
        }
    }
    out
}

/// Whether a collection entry's own finish is one of `filters.finishes` (any finish when there
/// are none). The entry's finish is named the way the game's `/meta` names it: `""` is
/// "Normal", and an MTG foil with a special style goes by that style ("Surge Foil").
fn matches_entry_finish(entry_finish: &str, card: &AnyCollectible, filters: &APICardSearchFilters) -> bool {
    let Some(wanted) = filters.finishes.as_ref().filter(|f| !f.is_empty()) else {
        return true;
    };
    let name = match (entry_finish, card) {
        ("", _) => "Normal",
        ("foil", AnyCollectible::Known(Card::Magic(m))) => m.foil_style.as_deref().unwrap_or("foil"),
        (finish, _) => finish,
    };
    wanted.iter().any(|w| w.eq_ignore_ascii_case(name))
}

fn matches_card_filters(card: &AnyCollectible, filters: &APICardSearchFilters) -> bool {
    match card {
        AnyCollectible::Known(card) => matches_known_card_filters(card, filters),
        AnyCollectible::Plugin(card) => matches_plugin_card_filters(card, filters),
    }
}

/// Plugin cards don't carry rarity/colors/mana/etc — a filter expressing one
/// of those constraints is treated as "not applicable" rather than
/// excluding the card. Only the fields `PluginCard` actually has
/// (name/set_code/collector_number/text) are checked.
fn matches_plugin_card_filters(card: &retrieval::PluginCard, filters: &APICardSearchFilters) -> bool {
    if let Some(ref v) = filters.name
        && !v.is_empty() && !card.name.to_lowercase().contains(&v.to_lowercase()) {
            return false;
        }
    if let Some(ref v) = filters.set_code
        && !v.is_empty() && !card.set_code.to_lowercase().contains(&v.to_lowercase()) {
            return false;
        }
    if let Some(ref v) = filters.collector_number
        && !v.is_empty() && card.collector_number != *v {
            return false;
        }
    if let Some(ref v) = filters.text
        && !v.is_empty() {
            let needle = v.to_lowercase();
            let in_name = card.name.to_lowercase().contains(&needle);
            let in_description = card
                .description
                .as_deref()
                .unwrap_or_default()
                .to_lowercase()
                .contains(&needle);
            if !in_name && !in_description {
                return false;
            }
        }
    true
}

fn matches_known_card_filters(card: &Card, filters: &APICardSearchFilters) -> bool {

    let name_lower: String;
    let set_lower: String;
    let cn: String;

    match card {
        Card::Magic(m) => {
            name_lower = m.name.to_lowercase();
            set_lower = m.set_code.to_lowercase();
            cn = m.collector_number.clone();
        }
        Card::Riftbound(r) => {
            name_lower = r.name.to_lowercase();
            set_lower = r.set_code.to_lowercase();
            cn = r.collector_number.clone();
        }
        Card::Pokemon(p) => {
            name_lower = p.name.to_lowercase();
            set_lower = p.set_code.to_lowercase();
            cn = p.collector_number.clone();
        }
    }

    if let Some(ref v) = filters.name
        && !v.is_empty() && !name_lower.contains(&v.to_lowercase()) {
            return false;
        }
    if let Some(ref v) = filters.set_code
        && !v.is_empty() && !set_lower.contains(&v.to_lowercase()) {
            return false;
        }
    if let Some(ref v) = filters.collector_number
        && !v.is_empty() && cn != *v {
            return false;
        }

    // A card matches if it has any one of the selected types.
    if let Some(ref any_types) = filters.any_types
        && !any_types.is_empty()
    {
        let card_types: Vec<&str> = match card {
            Card::Magic(m) => m.types.iter().map(String::as_str).collect(),
            Card::Riftbound(r) => vec![r.card_type.as_str()],
            Card::Pokemon(p) => vec![p.card_type.as_str()],
        };
        if !any_types.iter().any(|t| card_types.iter().any(|c| c.eq_ignore_ascii_case(t))) {
            return false;
        }
    }

    match card {
        Card::Magic(m) => {
            if let Some(ref v) = filters.artist
                && !v.is_empty() && !m.artist.to_lowercase().contains(&v.to_lowercase()) {
                    return false;
                }
            if let Some(ref v) = filters.text
                && !v.is_empty() && !m.text.to_lowercase().contains(&v.to_lowercase()) {
                    return false;
                }
            if let Some(ref rarity) = filters.rarity {
                let filter_rarity = models::Rarity::from(rarity.clone());
                if m.rarity != filter_rarity {
                    return false;
                }
            }
            if let Some(ref colors) = filters.color_identities
                && !colors.is_empty() {
                    let filter_colors: Vec<models::CardColour> =
                        colors.iter().map(|c| models::CardColour::from(c.clone())).collect();
                    if !filter_colors.iter().all(|c| m.color_identity.contains(c)) {
                        return false;
                    }
                }
        }
        Card::Riftbound(r) => {
            if let Some(ref v) = filters.artist
                && !v.is_empty()
                    && !r.artists.iter().any(|a| a.to_lowercase().contains(&v.to_lowercase()))
                {
                    return false;
                }
            if let Some(ref v) = filters.text
                && !v.is_empty() && !r.text.to_lowercase().contains(&v.to_lowercase()) {
                    return false;
                }
            if let Some(ref domains) = filters.domains
                && !domains.is_empty() {
                    let filter_domains: Vec<models::riftbound::CardDomain> =
                        domains.iter().map(|d| models::riftbound::CardDomain::from(d.clone())).collect();
                    if !filter_domains.iter().all(|d| r.domains.contains(d)) {
                        return false;
                    }
                }
        }
        Card::Pokemon(p) => {
            if let Some(ref energy) = filters.energy_types
                && !energy.is_empty() {
                    let filter_energy: Vec<models::pokemon::EnergyType> =
                        energy.iter().map(|e| models::pokemon::EnergyType::from(e.clone())).collect();
                    if !filter_energy.iter().all(|e| p.energy_types.contains(e)) {
                        return false;
                    }
                }
        }
    }

    true
}

/// Serializes a card's full detail (whichever provider it belongs to) into a
/// flat JSON object matching the shape the webui2 client already expects for
/// a merged "collection card" (see `PublicCollectionPage`).
fn card_to_public_json(card: &AnyCollectible) -> serde_json::Map<String, serde_json::Value> {
    let value = match card {
        AnyCollectible::Known(Card::Magic(m)) => {
            serde_json::to_value(crate::mtg_api::mtg_api_models::APICard::from(m.clone()))
        }
        AnyCollectible::Known(Card::Riftbound(r)) => serde_json::to_value(
            crate::riftbound_api::riftbound_api_models::APIRiftboundCard::from(r.clone()),
        ),
        AnyCollectible::Known(Card::Pokemon(p)) => serde_json::to_value(
            crate::pokemon_api::pokemon_api_models::APIPokemonCard::from(p.clone()),
        ),
        AnyCollectible::Plugin(p) => Ok(serde_json::Value::Object(plugin_card_to_public_json(p))),
    };
    match value {
        Ok(serde_json::Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    }
}

/// `PluginCard`'s own (snake_case) `Serialize` isn't used here — the merged
/// public collection JSON is camelCase everywhere else, and the webui2
/// client's generic card rendering expects an `image` field, not
/// `image_url` (matching the convention `AnyCard`/`cardImageUrl` already use
/// for Riftbound/Pokemon).
fn plugin_card_to_public_json(card: &retrieval::PluginCard) -> serde_json::Map<String, serde_json::Value> {
    let mut map = serde_json::Map::new();
    map.insert("name".to_string(), serde_json::Value::String(card.name.clone()));
    map.insert("setCode".to_string(), serde_json::Value::String(card.set_code.clone()));
    map.insert("setName".to_string(), serde_json::Value::String(card.set_name.clone()));
    map.insert(
        "collectorNumber".to_string(),
        serde_json::Value::String(card.collector_number.clone()),
    );
    if let Some(ref d) = card.description {
        map.insert("description".to_string(), serde_json::Value::String(d.clone()));
    }
    if let Some(ref img) = card.image_url {
        map.insert("image".to_string(), serde_json::Value::String(img.clone()));
    }
    map
}

/// 404s unless the collection exists, and rejects a deck.
///
/// A deck name reaching one of the card-mutation endpoints would write an orphaned row into
/// `cards`, since a deck's cards are served from `deck_cards`. Deck contents belong to
/// `/api/deck/cards/{id}/<action>` instead.
async fn validate_collection(
    storage: &PersistenceSystem,
    collection_id: &String,
) -> Result<(), ApiError> {
    let kind = storage
        .get_collection_kind(collection_id)
        .await
        .map_err(|e| crate::storage_error("Failed to verify collection", e))?;

    match kind {
        Some(models::CollectionKind::Collection) => Ok(()),
        Some(models::CollectionKind::Deck) => Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorPayload {
                error: format!(
                    "'{collection_id}' is a deck; use /api/deck/{collection_id}/cards"
                ),
            }),
        )),
        None => Err(crate::storage_error(
            "",
            persistence::PersistenceError::CollectionNotFound(collection_id.clone()).into(),
        )),
    }
}

/// Shared by the collection and deck add paths.
///
/// A card no configured system knows can't be hydrated later, so storing it would leave a
/// nameless row.
pub(crate) fn card_not_found(card_id: &str) -> ApiError {
    (
        StatusCode::NOT_FOUND,
        Json(ErrorPayload {
            error: format!("Card '{card_id}' wasn't found in any configured system or plugin"),
        }),
    )
}

pub(crate) fn card_id(card: &Card) -> &str {
    match card {
        Card::Magic(m) => &m.id,
        Card::Riftbound(r) => &r.id,
        Card::Pokemon(p) => &p.id,
    }
}

pub(crate) fn card_name(card: &Card) -> &str {
    match card {
        Card::Magic(m) => &m.name,
        Card::Riftbound(r) => &r.name,
        Card::Pokemon(p) => &p.name,
    }
}

fn collectible_name(card: &AnyCollectible) -> &str {
    match card {
        AnyCollectible::Known(c) => card_name(c),
        AnyCollectible::Plugin(p) => &p.name,
    }
}

fn collectible_set(card: &AnyCollectible) -> String {
    match card {
        AnyCollectible::Known(c) => c.get_set(),
        AnyCollectible::Plugin(p) => p.set_code.clone(),
    }
}

fn collectible_collector_number(card: &AnyCollectible) -> String {
    match card {
        AnyCollectible::Known(c) => c.get_collector_number(),
        AnyCollectible::Plugin(p) => p.collector_number.clone(),
    }
}

fn card_rarity_order(card: &Card) -> u8 {
    match card {
        Card::Magic(m) => match m.rarity {
            models::Rarity::Common => 0,
            models::Rarity::Uncommon => 1,
            models::Rarity::Rare => 2,
            models::Rarity::Mythic => 3,
            _ => 4,
        },
        Card::Riftbound(r) => match r.rarity {
            models::riftbound::RBRarity::Common => 0,
            models::riftbound::RBRarity::Uncommon => 1,
            models::riftbound::RBRarity::Rare => 2,
            models::riftbound::RBRarity::Epic => 3,
            _ => 4,
        },
        Card::Pokemon(p) => match p.rarity {
            models::pokemon::PokemonRarity::Common => 0,
            models::pokemon::PokemonRarity::Uncommon => 1,
            models::pokemon::PokemonRarity::Rare => 2,
            _ => 3,
        },
    }
}

fn collectible_rarity_order(card: &AnyCollectible) -> u8 {
    match card {
        AnyCollectible::Known(c) => card_rarity_order(c),
        // No rarity concept for a plugin card — sort it to the bottom.
        AnyCollectible::Plugin(_) => 5,
    }
}

fn sort_collection_cards(
    cards: &mut Vec<&models::CollectionCard>,
    card_data: &HashMap<String, AnyCollectible>,
    sort_by: &Option<crate::collections::collections_models::APISortField>,
    sort_order: &Option<crate::collections::collections_models::APISortOrder>,
    unit_prices: &HashMap<String, UnitPrices>,
) {
    use crate::collections::collections_models::{APISortField, APISortOrder};
    let desc = matches!(sort_order, Some(APISortOrder::Desc));
    // Same rule as `compute_value_breakdown`: "foil" uses the foil price,
    // every other finish the normal one.
    let price = |c: &models::CollectionCard| {
        unit_prices.get(&c.uuid).map(|u| if c.finish == "foil" { u.foil } else { u.normal }).filter(|p| *p > 0.0)
    };

    cards.sort_by(|a, b| {
        let card_a = card_data.get(&a.uuid);
        let card_b = card_data.get(&b.uuid);
        let ord = match sort_by.as_ref().unwrap_or(&APISortField::Name) {
            APISortField::Price => {
                let by_name = || card_a.map(collectible_name).unwrap_or("").cmp(card_b.map(collectible_name).unwrap_or(""));
                // Unpriced last whichever the order, so decided before `desc`.
                return match (price(a), price(b)) {
                    (Some(pa), Some(pb)) => {
                        let ord = pa.total_cmp(&pb);
                        if desc { ord.reverse() } else { ord }
                    }
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                }
                .then_with(by_name);
            }
            APISortField::Name => {
                let na = card_a.map(collectible_name).unwrap_or("");
                let nb = card_b.map(collectible_name).unwrap_or("");
                na.cmp(nb)
            }
            APISortField::Quantity => a.quantity.cmp(&b.quantity),
            APISortField::WantQuantity => a.want_quantity.cmp(&b.want_quantity),
            APISortField::SetCode => {
                let sa = card_a.map(collectible_set).unwrap_or_default();
                let sb = card_b.map(collectible_set).unwrap_or_default();
                sa.cmp(&sb)
            }
            APISortField::CollectorNumber => {
                let ca = card_a.map(collectible_collector_number).unwrap_or_default();
                let cb = card_b.map(collectible_collector_number).unwrap_or_default();
                ca.cmp(&cb)
            }
            APISortField::Rarity => {
                let ra = card_a.map(collectible_rarity_order).unwrap_or(0);
                let rb = card_b.map(collectible_rarity_order).unwrap_or(0);
                ra.cmp(&rb)
            }
            APISortField::Artist => {
                let aa = match card_a {
                    Some(AnyCollectible::Known(Card::Magic(m))) => m.artist.as_str(),
                    _ => "",
                };
                let ab = match card_b {
                    Some(AnyCollectible::Known(Card::Magic(m))) => m.artist.as_str(),
                    _ => "",
                };
                aa.cmp(ab)
            }
            APISortField::ReleaseDate => {
                let da = match card_a {
                    Some(AnyCollectible::Known(Card::Pokemon(p))) => p.release_date.as_deref().unwrap_or(""),
                    _ => "",
                };
                let db = match card_b {
                    Some(AnyCollectible::Known(Card::Pokemon(p))) => p.release_date.as_deref().unwrap_or(""),
                    _ => "",
                };
                da.cmp(db)
            }
        };
        if desc { ord.reverse() } else { ord }
    });
}

pub fn collection_routes() -> ApiRouter<GathersState> {
    async fn list(State(state): State<GathersState>) -> Result<Json<Vec<CollectionListEntry>>, ApiError> {
        let storage = &state.1.lock().await.storage;
        let collections = storage
            .list_collection_info()
            .await
            .map_err(|e| crate::storage_error("Failed to list collections", e))?;
        Ok(Json(
            collections
                .into_iter()
                .map(|c| CollectionListEntry {
                    id: c.name,
                    removable: c.removable,
                    kind: c.kind.into(),
                })
                .collect(),
        ))
    }

    async fn add(
        State(state): State<GathersState>,
        Json(input): Json<Collection>,
    ) -> Result<Json<CollectionAddResponse>, ApiError> {
        if demo_mode() { return Err(demo_err()); }
        validate_collection_name(&input.id)?;

        let storage = &mut state.1.lock().await.storage;

        if collection_exists(storage, &input.id).await? {
            return Err(crate::storage_error(
                "",
                persistence::PersistenceError::CollectionExists(input.id).into(),
            ));
        }
        let collection_id = storage
            .add_collection(input.id.clone(), input.kind.into())
            .await
            .map_err(|e| crate::storage_error("Failed to add collection", e))?;
        Ok(Json(CollectionAddResponse { id: collection_id, name: input.id }))
    }

    async fn remove(
        State(state): State<GathersState>,
        Path(id): Path<String>,
        Query(query): Query<CollectionRemoveQuery>,
    ) -> Result<Json<CollectionRemoveResponse>, ApiError> {
        if demo_mode() { return Err(demo_err()); }

        let storage = &mut state.1.lock().await.storage;
        let move_to = query.keep_cards_in_collection.filter(|c| !c.is_empty());
        let message = storage
            .remove_collection(&id, move_to)
            .await
            .map_err(|e| crate::storage_error("Failed to remove collection", e))?;
        Ok(Json(CollectionRemoveResponse { message }))
    }

    async fn rename(
        State(state): State<GathersState>,
        Path(id): Path<String>,
        Json(input): Json<CollectionRenameRequest>,
    ) -> Result<Json<Collection>, ApiError> {
        if demo_mode() { return Err(demo_err()); }
        validate_collection_name(&input.new_id)?;

        let storage = &mut state.1.lock().await.storage;
        storage
            .rename_collection(&id, &input.new_id)
            .await
            .map_err(|e| crate::storage_error("Failed to rename collection", e))?;

        // Read the kind back rather than assuming: renaming a deck leaves it a deck, and reporting
        // it as a plain collection would have the client send its next card edit to the wrong
        // endpoint.
        let kind = storage
            .get_collection_kind(&input.new_id)
            .await
            .map_err(|e| crate::storage_error("Failed to read collection kind", e))?
            .unwrap_or_default();

        Ok(Json(Collection {
            id: input.new_id,
            kind: kind.into(),
        }))
    }

    /// Converts a collection to a deck or back, carrying its cards across.
    ///
    /// Lives here rather than on `/api/deck` because it changes what the collection *is*, and the
    /// target may not be a deck yet; `require_deck` would reject half the calls.
    async fn set_kind(
        State(state): State<GathersState>,
        Path(id): Path<String>,
        Json(input): Json<CollectionKindChange>,
    ) -> Result<Json<Collection>, ApiError> {
        if demo_mode() { return Err(demo_err()); }

        let storage = &mut state.1.lock().await.storage;
        let kind: models::CollectionKind = input.kind.into();
        if !storage
            .set_collection_kind(&id, kind)
            .await
            .map_err(|e| crate::storage_error("Failed to convert collection", e))?
        {
            return Err((
                StatusCode::NOT_FOUND,
                Json(ErrorPayload {
                    error: format!("Collection '{id}' not found"),
                }),
            ));
        }

        Ok(Json(Collection {
            id,
            kind: kind.into(),
        }))
    }

    #[axum::debug_handler]
    async fn move_to(
        State(state): State<GathersState>,
        Path(to_collection_id): Path<String>,
        Json(input): Json<Vec<CollectionCard>>,
    ) -> Result<Json<()>, ApiError> {
        if demo_mode() { return Err(demo_err()); }
        let storage = &mut state.1.lock().await.storage;

        // Cards move between things that record ownership. Without this, a deck named as the
        // destination would have orphaned rows written into `cards` under its name
        validate_collection(storage, &to_collection_id).await?;

        let cards: Vec<models::CollectionCard> = input.iter().map(|card| card.into()).collect();
        storage
            .move_cards_between_collections(&cards, to_collection_id)
            .await
            .map_err(|e| crate::storage_error("Failed to move cards", e))?;
        Ok(Json(()))
    }

    async fn share_list(
        State(state): State<GathersState>,
        Path(id): Path<String>,
    ) -> Result<Json<Vec<ShareLinkResponse>>, ApiError> {
        let storage = &state.1.lock().await.storage;

        match storage.list_share_links(&id).await {
            Ok(links) => Ok(Json(links.into_iter().map(ShareLinkResponse::from).collect())),
            Err(e) => Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorPayload {
                    error: format!("Failed to list share links. {e}"),
                }),
            )),
        }
    }

    async fn share_create(
        State(state): State<GathersState>,
        Path(id): Path<String>,
    ) -> Result<Json<ShareLinkResponse>, ApiError> {
        if demo_mode() { return Err(demo_err()); }

        let storage = &mut state.1.lock().await.storage;
        // Existence only, not `validate_collection`: decks are shareable, and that guard's
        // remediation (use /api/deck/cards/{id}/list) has nothing to do with share links
        if !collection_exists(storage, &id).await? {
            return Err(crate::storage_error(
                "",
                persistence::PersistenceError::CollectionNotFound(id.clone()).into(),
            ));
        }

        match storage.create_share_link(&id).await {
            Ok(link) => Ok(Json(link.into())),
            Err(e) => Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorPayload {
                    error: format!("Failed to create share link. {e}"),
                }),
            )),
        }
    }

    async fn share_revoke(
        State(state): State<GathersState>,
        Path((id, token)): Path<(String, String)>,
    ) -> Result<Json<ShareLinkRevokeResponse>, ApiError> {
        if demo_mode() { return Err(demo_err()); }

        let storage = &mut state.1.lock().await.storage;

        match storage.revoke_share_link(&id, &token).await {
            Ok(revoked) => Ok(Json(ShareLinkRevokeResponse { revoked })),
            Err(e) => Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorPayload {
                    error: format!("Failed to revoke share link. {e}"),
                }),
            )),
        }
    }

    fn validate_collection_name(name: &str) -> Result<(), ApiError> {
        if name.trim().is_empty() {
            return Err(crate::bad_request("Collection name cannot be empty"));
        }
        if name.trim() != name {
            return Err(crate::bad_request(
                "Collection name can't start or end with whitespace",
            ));
        }
        // These would be unreachable: they're path segments in every
        // `/collection/.../{id}` URL, and get normalized away.
        if name == "." || name == ".." {
            return Err(crate::bad_request("Collection name can't be '.' or '..'"));
        }
        if name.len() > 255 {
            return Err(crate::bad_request("Collection name too long (max 255 characters)"));
        }
        if name.chars().any(|c| c.is_control()) {
            return Err(crate::bad_request("Collection name contains invalid characters"));
        }
        Ok(())
    }

    async fn collection_exists(
        storage: &PersistenceSystem,
        collection_id: &String,
    ) -> Result<bool, ApiError> {
        let collections = storage
            .list_collections(None)
            .await
            .map_err(|e| crate::storage_error("Failed to verify collection", e))?;
        Ok(collections.contains(collection_id))
    }


    async fn mutate_card_quantities(
        storage: &mut PersistenceSystem,
        collection_id: &str,
        uuid: String,
        finish: &str,
        quantity: i32,
        provider: String,
    ) -> Result<Json<Vec<CollectionCard>>, ApiError> {
        let now = chrono::Utc::now();
        let now_str = now.to_rfc3339();

        match storage
            .add_card_to_collection(
                &collection_id.to_string(),
                &uuid,
                finish,
                quantity,
                &now_str,
                &provider,
            )
            .await
        {
            Ok(card) => Ok(Json(vec![CollectionCard {
                id: card.uuid.to_string(),
                finish: card.finish,
                quantity: card.quantity,
                want_quantity: card.want_quantity,
                collection_id: collection_id.to_string(),
                time_added: DateTime::parse_from_rfc3339(&card.time_added)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
                provider: card.provider,
            }])),
            Err(e) => Err(crate::storage_error("Failed to change card quantity in collection", e)),
        }
    }

    async fn cards_add(
        State(state): State<GathersState>,
        Path(collection_id): Path<String>,
        Json(input): Json<CardToAdd>,
    ) -> Result<Json<Vec<CollectionCard>>, ApiError> {
        // Adding is allowed in demo mode, removing isn't — so this can't
        // double as a remove with a negative quantity.
        if input.quantity <= 0 {
            return Err(crate::bad_request("Quantity must be at least 1"));
        }
        let (pricing_enabled, preferred_currency) = {
            let ret = state.0.lock().await;
            (ret.pricing_enabled, ret.preferred_currency.clone())
        };
        let purchase_price = input.purchase_price.filter(|_| pricing_enabled);
        if let Some(price) = purchase_price {
            persistence::validate_price(price).map_err(crate::bad_request)?;
        }
        let purchase_currency = input.purchase_currency.clone().unwrap_or(preferred_currency);
        if purchase_price.is_some() {
            persistence::validate_currency(&purchase_currency).map_err(crate::bad_request)?;
        }

        let provider = resolve_provider(&state, &input.id, input.provider.as_deref()).await;
        if provider.is_empty() {
            return Err(card_not_found(&input.id));
        }

        let storage = &mut state.1.lock().await.storage;
        validate_collection(storage, &collection_id).await?;

        let result = mutate_card_quantities(
            storage,
            &collection_id,
            input.id.clone(),
            &input.finish,
            input.quantity,
            provider.clone(),
        )
        .await?;
        if storage.price_history_enabled() {
            crate::price_history::spawn_record_cards(&state, provider.clone(), vec![input.id.clone()]);
        }

        // Record purchase history only when a positive price is supplied.
        if purchase_price.is_some_and(|p| p > 0.0) {
            let now = chrono::Utc::now().to_rfc3339();
            if let Err(e) = storage
                .record_purchase(
                    &collection_id,
                    &input.id,
                    &input.finish,
                    input.quantity,
                    purchase_price,
                    &purchase_currency,
                    &provider,
                    &now,
                )
                .await
            {
                tracing::warn!(error = %e, card = %input.id, "Failed to record purchase");
            }
        }

        Ok(result)
    }

    async fn cards_remove(
        State(state): State<GathersState>,
        Path(collection_id): Path<String>,
        Json(input): Json<CardToAdd>,
    ) -> Result<Json<Vec<CollectionCard>>, ApiError> {
        if demo_mode() { return Err(demo_err()); }
        // A negative quantity would add cards instead.
        if input.quantity <= 0 {
            return Err(crate::bad_request("Quantity must be at least 1"));
        }
        let storage = &mut state.1.lock().await.storage;
        validate_collection(storage, &collection_id).await?;

        mutate_card_quantities(
            storage,
            &collection_id,
            input.id,
            &input.finish,
            -input.quantity,
            "".to_string(),
        )
        .await
    }

    async fn cards_want_adjust(
        State(state): State<GathersState>,
        Path(collection_id): Path<String>,
        Json(input): Json<AdjustWantQuantityRequest>,
    ) -> Result<Json<CollectionCard>, ApiError> {
        // Mirrors add (allowed) vs. delete (not) for owned cards.
        if demo_mode() && input.delta < 0 { return Err(demo_err()); }

        // Only used if the card doesn't already have a row in the collection;
        // an existing row keeps its own provider regardless. Lowering the
        // want of a card that no system knows any more is still fine.
        let provider = resolve_provider(&state, &input.id, input.provider.as_deref()).await;
        if provider.is_empty() && input.delta > 0 {
            return Err(card_not_found(&input.id));
        }

        let storage = &mut state.1.lock().await.storage;
        validate_collection(storage, &collection_id).await?;

        let result = storage
            .adjust_want_quantity(&collection_id, &input.id, input.delta, &provider)
            .await;
        if let Ok(card) = &result
            && input.delta > 0
            && storage.price_history_enabled()
        {
            crate::price_history::spawn_record_cards(&state, card.provider.clone(), vec![card.uuid.clone()]);
        }
        match result {
            Ok(card) => Ok(Json(CollectionCard {
                id: card.uuid,
                finish: card.finish,
                quantity: card.quantity,
                want_quantity: card.want_quantity,
                collection_id: collection_id.clone(),
                time_added: DateTime::parse_from_rfc3339(&card.time_added)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
                provider: card.provider,
            })),
            Err(e) => Err(crate::storage_error("Failed to adjust want quantity", e)),
        }
    }

    async fn cards_get(
        State(state): State<GathersState>,
        Path(collection_id): Path<String>,
        Query(query): Query<CollectionCardsQuery>,
    ) -> Result<Json<Vec<CollectionCard>>, ApiError> {
        let collection_params = CollectionCardsParams {
            offset: query.offset,
            limit: query.limit.min(crate::MAX_PAGE_SIZE),
            sort_by: query.sort_by.map(persistence::CollectionSortField::from),
            sort_order: query.sort_order.map(models::filters::SortOrder::from),
            provider: query.provider,
            providers: query.providers
                .as_deref()
                .map(|s| s.split(',').map(str::to_string).collect())
                .unwrap_or_default(),
            enabled_plugin_providers: Some(enabled_plugin_providers(&state).await),
        };
        let cards = state
            .1
            .lock()
            .await
            .storage
            .get_cards_in_collection_paginated(&collection_id, collection_params)
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorPayload {
                        error: format!("Failed to get cards from collection. {e}"),
                    }),
                )
            })?;

        let response_cards = cards
            .into_iter()
            .map(|card| CollectionCard {
                id: card.uuid,
                finish: card.finish,
                quantity: card.quantity,
                want_quantity: card.want_quantity,
                collection_id: collection_id.clone(),
                time_added: DateTime::parse_from_rfc3339(&card.time_added)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
                provider: card.provider,
            })
            .collect();

        Ok(Json(response_cards))
    }

    async fn collection_cards_count(
        State(state): State<GathersState>,
        Path(collection_id): Path<String>,
        Query(query): Query<CollectionCardsQuery>,
    ) -> Result<Json<usize>, ApiError> {
        let enabled_plugins = enabled_plugin_providers(&state).await;
        let storage = &mut state.1.lock().await.storage;
        let providers: Vec<String> = if let Some(p) = query.provider {
            vec![p]
        } else {
            query.providers
                .as_deref()
                .map(|s| s.split(',').map(str::to_string).collect())
                .unwrap_or_default()
        };

        match storage.get_cards_in_collection_count(collection_id, &providers, Some(&enabled_plugins)).await {
            Ok(count) => Ok(Json(count)),
            Err(e) => Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorPayload {
                    error: format!("Failed to get card count for collection. {e}"),
                }),
            )),
        }
    }

    async fn search_temp(
        State(state): State<GathersState>,
        Query(query): Query<CollectionsSearchQuery>,
        Json(input): Json<APICardSearchFilters>,
    ) -> Result<Json<Vec<ResultCard>>, ApiError> {
        // Cloned out so the shared state isn't locked for the whole query.
        let ret = state.0.lock().await.require_mtg()?.clone();
        crate::check_unique_mode(&ret, input.unique.as_deref())?;

        match ret
            .search_cards(input.into(), query.offset.into(), query.page_size.min(crate::MAX_PAGE_SIZE).into())
            .await
        {
            Ok(result) => Ok(Json(
                result
                    .iter()
                    .filter_map(|c| match c {
                        Card::Magic(m) => Some(m),
                        _ => None,
                    })
                    .map(|c| ResultCard {
                        mtg_card: ResultCardInner {
                            id: c.id.clone(),
                            name: c.name.clone(),
                            set_code: c.set_code.clone(),
                            card_identifiers: CardIdentInner {
                                scryfall_id: c.card_identifiers.scryfall_id.clone(),
                            },
                        },
                    })
                    .collect(),
            )),
            Err(e) => Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorPayload {
                    error: format!("Failed to search cards. {e}"),
                }),
            )),
        }
    }

    /// Optional CSV column-header overrides for import/export, shared by
    /// both endpoints (as query params on export, matching-named multipart
    /// text fields on import — see `build_csv_mapping`). `preset` names one
    /// of `persistence::CsvFieldMapping`'s built-in third-party formats
    /// (e.g. `tcgplayer`); any of the `*_field` overrides given on top
    /// of it replace just that one field, preset or not. Defaults (nothing
    /// given at all) reproduce gathers' own original fixed CSV format.
    #[derive(Debug, Default, serde::Deserialize, schemars::JsonSchema)]
    struct CsvMappingParams {
        #[serde(default)]
        preset: Option<String>,
        #[serde(default)]
        set_code_field: Option<String>,
        #[serde(default)]
        collector_number_field: Option<String>,
        #[serde(default)]
        quantity_field: Option<String>,
        #[serde(default)]
        foil_quantity_field: Option<String>,
        #[serde(default)]
        provider_field: Option<String>,
        #[serde(default)]
        finish_field: Option<String>,
        #[serde(default)]
        want_quantity_field: Option<String>,
    }

    /// The layout the legacy mapping params describe: a preset (gathers'
    /// own format by default) with any `*_field` header overrides applied —
    /// adding that field's column when the preset lacks it.
    fn build_csv_mapping(params: &CsvMappingParams) -> Result<persistence::CsvLayout, ApiError> {
        let mut layout = match params.preset.as_deref() {
            None | Some("") => persistence::CsvLayout::gathers(),
            Some(name) => persistence::CsvLayout::preset(name).ok_or_else(|| {
                let known: Vec<String> = persistence::CsvLayout::presets().into_iter().map(|p| p.id).collect();
                crate::bad_request(format!("Unknown CSV mapping preset '{name}' (known presets: {})", known.join(", ")))
            })?,
        };
        for (field, value) in [
            (persistence::CsvField::SetCode, &params.set_code_field),
            (persistence::CsvField::CollectorNumber, &params.collector_number_field),
            (persistence::CsvField::Quantity, &params.quantity_field),
            (persistence::CsvField::FoilQuantity, &params.foil_quantity_field),
            (persistence::CsvField::Provider, &params.provider_field),
            (persistence::CsvField::Finish, &params.finish_field),
            (persistence::CsvField::WantQuantity, &params.want_quantity_field),
        ] {
            if let Some(header) = value.as_ref().filter(|h| !h.is_empty()) {
                layout.set_header(field, header.clone());
            }
        }
        Ok(layout)
    }

    #[derive(Debug, serde::Serialize, schemars::JsonSchema)]
    struct CsvFieldInfo {
        field: persistence::CsvField,
        label: &'static str,
        description: &'static str,
        /// Header gathers' own format uses for it.
        default_header: &'static str,
        import_use: persistence::CsvImportUse,
    }

    #[derive(Debug, serde::Serialize, schemars::JsonSchema)]
    struct CsvLayoutsInfo {
        /// Every field a CSV column can hold.
        fields: Vec<CsvFieldInfo>,
        /// Built-in layouts, gathers' own first.
        presets: Vec<persistence::CsvPreset>,
    }

    /// The fields CSV import/export understands and the built-in layouts
    /// (gathers' own and popular collection managers').
    async fn csv_layouts() -> Json<CsvLayoutsInfo> {
        Json(CsvLayoutsInfo {
            fields: persistence::CsvField::ALL
                .into_iter()
                .map(|field| CsvFieldInfo {
                    field,
                    label: field.label(),
                    description: field.description(),
                    default_header: field.default_header(),
                    import_use: field.import_use(),
                })
                .collect(),
            presets: persistence::CsvLayout::presets(),
        })
    }

    /// Exports with the legacy query params (see `CsvMappingParams`).
    async fn export(
        state: State<GathersState>,
        Path(collection_id): Path<String>,
        Query(mapping_params): Query<CsvMappingParams>,
    ) -> Result<Response, ApiError> {
        let layout = build_csv_mapping(&mapping_params)?;
        export_with(state, collection_id, layout).await
    }

    /// Exports with exactly the given columns, in order.
    async fn export_layout(
        state: State<GathersState>,
        Path(collection_id): Path<String>,
        Json(layout): Json<persistence::CsvLayout>,
    ) -> Result<Response, ApiError> {
        export_with(state, collection_id, layout).await
    }

    async fn export_with(
        State(state): State<GathersState>,
        collection_id: String,
        layout: persistence::CsvLayout,
    ) -> Result<Response, ApiError> {
        let retrievals: Vec<RetrievalSystem> = {
            let guard = state.0.lock().await;
            [guard.mtg.clone(), guard.riftbound.clone(), guard.pokemon.clone()]
                .into_iter()
                .flatten()
                .collect()
        };

        let csv = state
            .1
            .lock()
            .await
            .storage
            .export_collection(&collection_id, &retrievals, &layout)
            .await
            .map_err(|e| crate::storage_error("Export failed", e))?;

        let safe_filename: String = collection_id
            .chars()
            .filter(|c| *c != '"' && *c != '\\' && !c.is_control())
            .collect();
        let filename = format!("attachment; filename=\"{safe_filename}.csv\"");
        Ok(Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, HeaderValue::from_static("text/csv"))
            .header(
                header::CONTENT_DISPOSITION,
                HeaderValue::from_str(&filename).unwrap_or_else(|_| {
                    HeaderValue::from_static("attachment; filename=\"collection.csv\"")
                }),
            )
            .body(axum::body::Body::from(csv))
            .unwrap())
    }

    async fn import(
        State(state): State<GathersState>,
        mut multipart: Multipart,
    ) -> Result<Json<()>, ApiError> {
        if demo_mode() { return Err(demo_err()); }
        let mut file_bytes: Option<Vec<u8>> = None;
        let mut collection_name: Option<String> = None;
        let mut mapping_params = CsvMappingParams::default();
        let mut layout: Option<persistence::CsvLayout> = None;

        while let Some(field) = multipart.next_field().await.map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(ErrorPayload {
                    error: format!("Failed to read multipart field: {e}"),
                }),
            )
        })? {
            let name = field.name().map(str::to_string);
            match name.as_deref() {
                Some("file") => {
                    file_bytes = Some(field.bytes().await.map_err(|e| {
                        (
                            StatusCode::BAD_REQUEST,
                            Json(ErrorPayload {
                                error: format!("Failed to read file bytes: {e}"),
                            }),
                        )
                    })?.to_vec());
                }
                Some("collection") => {
                    collection_name = Some(field.text().await.map_err(|e| {
                        (
                            StatusCode::BAD_REQUEST,
                            Json(ErrorPayload {
                                error: format!("Failed to read collection field: {e}"),
                            }),
                        )
                    })?);
                }
                // Which column holds which field, as a JSON `CsvLayout`.
                // Replaces the legacy params below when given.
                Some("layout") => {
                    let text = field
                        .text()
                        .await
                        .map_err(|e| crate::bad_request(format!("Failed to read 'layout' field: {e}")))?;
                    let parsed: persistence::CsvLayout = serde_json::from_str(&text)
                        .map_err(|e| crate::bad_request(format!("Invalid 'layout' field: {e}")))?;
                    layout = Some(parsed);
                }
                // Optional CSV field-mapping overrides — see `CsvMappingParams`.
                Some(field_name @ ("preset" | "set_code_field" | "collector_number_field"
                    | "quantity_field" | "foil_quantity_field" | "provider_field"
                    | "finish_field" | "want_quantity_field")) => {
                    let value = field.text().await.map_err(|e| {
                        (
                            StatusCode::BAD_REQUEST,
                            Json(ErrorPayload {
                                error: format!("Failed to read '{field_name}' field: {e}"),
                            }),
                        )
                    })?;
                    let target = match field_name {
                        "preset" => &mut mapping_params.preset,
                        "set_code_field" => &mut mapping_params.set_code_field,
                        "collector_number_field" => &mut mapping_params.collector_number_field,
                        "quantity_field" => &mut mapping_params.quantity_field,
                        "foil_quantity_field" => &mut mapping_params.foil_quantity_field,
                        "provider_field" => &mut mapping_params.provider_field,
                        "finish_field" => &mut mapping_params.finish_field,
                        "want_quantity_field" => &mut mapping_params.want_quantity_field,
                        _ => unreachable!(),
                    };
                    *target = Some(value);
                }
                _ => {}
            }
        }

        let mapping = match layout {
            Some(layout) => layout,
            None => build_csv_mapping(&mapping_params)?,
        };

        let bytes = file_bytes.ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(ErrorPayload {
                    error: "No file provided".to_string(),
                }),
            )
        })?;

        let collection_name = collection_name.unwrap_or_else(|| "New Collection".to_string());
        validate_collection_name(&collection_name)?;

        // Importing under an existing deck's name would write orphaned rows into `cards` and
        // report success. `import_csv` creates the collection with INSERT OR IGNORE, so it would
        // leave the deck row alone and carry on
        {
            let storage = &state.1.lock().await.storage;
            if storage
                .get_collection_kind(&collection_name)
                .await
                .map_err(|e| crate::storage_error("Failed to verify collection", e))?
                == Some(models::CollectionKind::Deck)
            {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(ErrorPayload {
                        error: format!("'{collection_name}' is a deck; CSV import targets collections"),
                    }),
                ));
            }
        }

        let mut tmp = tempfile::NamedTempFile::new().map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorPayload {
                    error: format!("Failed to create temp file: {e}"),
                }),
            )
        })?;
        std::io::Write::write_all(&mut tmp, &bytes).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorPayload {
                    error: format!("Failed to write temp file: {e}"),
                }),
            )
        })?;
        let tmp_path = tmp.path().to_string_lossy().to_string();

        let retrievals: Vec<RetrievalSystem> = {
            let guard = state.0.lock().await;
            [guard.mtg.clone(), guard.riftbound.clone(), guard.pokemon.clone()]
                .into_iter()
                .flatten()
                .collect()
        };

        state
            .1
            .lock()
            .await
            .storage
            .import_csv(tmp_path, collection_name, &retrievals, None, &mapping)
            .await
            .map_err(|e| crate::storage_error("Import failed", e))?;

        // Imported cards get today's prices too. Re-recording cards that
        // already had them today just overwrites them with the same values.
        for system in retrievals {
            crate::price_history::spawn_snapshot(state.0.clone(), state.1.clone(), system);
        }

        Ok(Json(()))
    }

    async fn collection_cards_search(
        State(state): State<GathersState>,
        Path(collection_id): Path<String>,
        Query(query): Query<CollectionCardsQuery>,
        Json(filters): Json<APICardSearchFilters>,
    ) -> Result<Json<Vec<CollectionCard>>, ApiError> {
        let all_params = CollectionCardsParams {
            offset: 0,
            limit: i64::MAX as usize,
            sort_by: None,
            sort_order: None,
            provider: query.provider.clone(),
            providers: query.providers.as_deref()
                .map(|s| s.split(',').map(str::to_string).collect())
                .unwrap_or_default(),
            enabled_plugin_providers: Some(enabled_plugin_providers(&state).await),
        };

        let collection_cards = state
            .1
            .lock()
            .await
            .storage
            .get_cards_in_collection_paginated(&collection_id, all_params)
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorPayload { error: format!("Failed to get cards from collection. {e}") }),
                )
            })?;

        let mut by_provider: HashMap<String, Vec<models::CollectionCard>> = HashMap::new();
        for card in collection_cards {
            by_provider.entry(card.provider.clone()).or_default().push(card);
        }

        let ids_by_provider: HashMap<String, Vec<String>> = by_provider
            .iter()
            .map(|(provider, cards)| (provider.clone(), cards.iter().map(|c| c.uuid.clone()).collect()))
            .collect();
        let card_data = hydrate_collectibles(&state, &ids_by_provider).await;

        let mut matched: Vec<&models::CollectionCard> = by_provider
            .values()
            .flatten()
            .filter(|cc| {
                card_data
                    .get(&cc.uuid)
                    .map(|card| {
                        matches_card_filters(card, &filters)
                            && matches_entry_finish(&cc.finish, card, &filters)
                    })
                    .unwrap_or(false)
            })
            .collect();

        let unit_prices = if filters.sort_by == Some(APISortField::Price) {
            lookup_unit_prices(&state, ids_by_provider).await.0
        } else {
            HashMap::new()
        };
        sort_collection_cards(&mut matched, &card_data, &filters.sort_by, &filters.sort_order, &unit_prices);

        let page: Vec<CollectionCard> = matched
            .into_iter()
            .skip(query.offset)
            .take(query.limit.min(crate::MAX_PAGE_SIZE))
            .map(|cc| CollectionCard {
                id: cc.uuid.clone(),
                finish: cc.finish.clone(),
                quantity: cc.quantity,
                want_quantity: cc.want_quantity,
                collection_id: collection_id.clone(),
                time_added: DateTime::parse_from_rfc3339(&cc.time_added)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
                provider: cc.provider.clone(),
            })
            .collect();

        Ok(Json(page))
    }

    async fn collection_cards_search_count(
        State(state): State<GathersState>,
        Path(collection_id): Path<String>,
        Query(query): Query<CollectionCardsQuery>,
        Json(filters): Json<APICardSearchFilters>,
    ) -> Result<Json<usize>, ApiError> {
        let all_params = CollectionCardsParams {
            offset: 0,
            limit: i64::MAX as usize,
            sort_by: None,
            sort_order: None,
            provider: query.provider.clone(),
            providers: query.providers.as_deref()
                .map(|s| s.split(',').map(str::to_string).collect())
                .unwrap_or_default(),
            enabled_plugin_providers: Some(enabled_plugin_providers(&state).await),
        };

        let collection_cards = state
            .1
            .lock()
            .await
            .storage
            .get_cards_in_collection_paginated(&collection_id, all_params)
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorPayload { error: format!("Failed to get cards from collection. {e}") }),
                )
            })?;

        let mut by_provider: HashMap<String, Vec<models::CollectionCard>> = HashMap::new();
        for card in collection_cards {
            by_provider.entry(card.provider.clone()).or_default().push(card);
        }

        let ids_by_provider: HashMap<String, Vec<String>> = by_provider
            .iter()
            .map(|(provider, cards)| (provider.clone(), cards.iter().map(|c| c.uuid.clone()).collect()))
            .collect();
        let card_data = hydrate_collectibles(&state, &ids_by_provider).await;

        let count = by_provider
            .values()
            .flatten()
            .filter(|cc| {
                card_data
                    .get(&cc.uuid)
                    .map(|card| {
                        matches_card_filters(card, &filters)
                            && matches_entry_finish(&cc.finish, card, &filters)
                    })
                    .unwrap_or(false)
            })
            .count();

        Ok(Json(count))
    }

    async fn purchase_history(
        State(state): State<GathersState>,
        Path((collection_id, card_uuid)): Path<(String, String)>,
    ) -> Result<Json<PurchaseHistoryResponse>, ApiError> {
        let storage = &state.1.lock().await.storage;
        match storage.get_purchase_history(&collection_id, &card_uuid).await {
            Ok(entries) => Ok(Json(PurchaseHistoryResponse { entries })),
            Err(e) => Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorPayload {
                    error: format!("Failed to get purchase history. {e}"),
                }),
            )),
        }
    }

    /// A card's recorded daily prices (see `ServerConfig::price_history_enabled`).
    /// Not tied to a collection: prices are kept per card, for every card any
    /// collection tracks. `provider` is the one stored on the collection card.
    async fn price_history(
        State(state): State<GathersState>,
        Path((provider, card_uuid)): Path<(String, String)>,
    ) -> Result<Json<PriceHistoryResponse>, ApiError> {
        let storage = state.1.lock().await.storage.clone();
        let enabled = storage.price_history_enabled();
        match storage.get_price_history(&provider, &card_uuid).await {
            Ok(entries) => Ok(Json(PriceHistoryResponse { enabled, entries })),
            Err(e) => Err(crate::storage_error("Failed to get price history", e)),
        }
    }

    async fn collection_value_breakdown(
        State(state): State<GathersState>,
        Path(collection_id): Path<String>,
    ) -> Result<Json<CollectionValueBreakdown>, ApiError> {
        let pricing = load_collection_pricing(&state, &collection_id).await?;
        Ok(Json(compute_value_breakdown(&pricing.cards, &pricing.unit_prices, &pricing.purchase_totals)))
    }

    #[derive(serde::Deserialize, schemars::JsonSchema)]
    struct UpdatePurchaseEntryBody {
        quantity: i32,
        price_per_unit: Option<f64>,
        /// ISO 4217 code; left unchanged when omitted.
        #[serde(default)]
        currency: Option<String>,
    }

    async fn delete_purchase_entry(
        State(state): State<GathersState>,
        Path((collection_id, entry_id)): Path<(String, i64)>,
    ) -> Result<StatusCode, ApiError> {
        if demo_mode() { return Err(demo_err()); }
        let found = state
            .1
            .lock()
            .await
            .storage
            .delete_purchase_entry(&collection_id, entry_id)
            .await
            .map_err(|e| (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorPayload { error: format!("Failed to delete entry. {e}") }),
            ))?;
        if found { Ok(StatusCode::NO_CONTENT) } else { Ok(StatusCode::NOT_FOUND) }
    }

    async fn update_purchase_entry(
        State(state): State<GathersState>,
        Path((collection_id, entry_id)): Path<(String, i64)>,
        Json(body): Json<UpdatePurchaseEntryBody>,
    ) -> Result<StatusCode, ApiError> {
        if demo_mode() { return Err(demo_err()); }
        let result = state
            .1
            .lock()
            .await
            .storage
            .update_purchase_entry(
                &collection_id,
                entry_id,
                body.quantity,
                body.price_per_unit,
                body.currency.as_deref(),
            )
            .await
            .map_err(|e| (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorPayload { error: format!("Failed to update entry. {e}") }),
            ))?;
        match result {
            UpdateEntryResult::Updated => Ok(StatusCode::NO_CONTENT),
            UpdateEntryResult::NotFound => Ok(StatusCode::NOT_FOUND),
            UpdateEntryResult::ValidationError(msg) => Err((
                StatusCode::BAD_REQUEST,
                Json(ErrorPayload { error: msg }),
            )),
        }
    }

    async fn all_purchase_history(
        State(state): State<GathersState>,
        Path(collection_id): Path<String>,
    ) -> Result<Json<CollectionAllPurchaseHistoryResponse>, ApiError> {
        let entries = state
            .1
            .lock()
            .await
            .storage
            .get_all_purchase_history(&collection_id)
            .await
            .map_err(|e| (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorPayload { error: format!("Failed to get purchase history. {e}") }),
            ))?;

        let mut uuids_by_provider: HashMap<String, Vec<String>> = HashMap::new();
        for entry in &entries {
            uuids_by_provider
                .entry(entry.provider.clone())
                .or_default()
                .push(entry.card_uuid.clone());
        }
        for ids in uuids_by_provider.values_mut() {
            ids.sort();
            ids.dedup();
        }

        let card_info = hydrate_collectibles(&state, &uuids_by_provider).await;

        let result = entries
            .into_iter()
            .map(|e| {
                let card = card_info.get(&e.card_uuid);
                CollectionPurchaseHistoryEntry {
                    id: e.id,
                    card_name: card.map(|c| collectible_name(c).to_string()),
                    set_code: card.map(collectible_set),
                    card_uuid: e.card_uuid,
                    finish: e.finish,
                    quantity: e.quantity,
                    price_per_unit: e.price_per_unit,
                    currency: e.currency,
                    provider: e.provider,
                    recorded_at: e.recorded_at,
                }
            })
            .collect();

        Ok(Json(CollectionAllPurchaseHistoryResponse { entries: result }))
    }

    ApiRouter::new()
        .api_route("/list", get(list))
        .api_route("/add", post(add))
        .api_route("/remove/{id}", post(remove))
        .api_route("/rename/{id}", post(rename))
        .api_route("/kind/{id}", post(set_kind))
        .api_route("/move/{id}", post(move_to))
        .api_route("/share/{id}", get(share_list).post(share_create))
        .api_route("/share/{id}/{token}", delete(share_revoke))
        .api_route("/cards/{id}/list", get(cards_get))
        .api_route("/cards/{id}/count", get(collection_cards_count))
        .api_route("/cards/{id}/search", post(collection_cards_search))
        .api_route("/cards/{id}/search/count", post(collection_cards_search_count))
        .api_route("/search", post(search_temp))
        .api_route("/cards/{id}/add", post(cards_add))
        .api_route("/cards/{id}/delete", post(cards_remove))
        .api_route("/cards/{id}/want", post(cards_want_adjust))
        .api_route("/cards/{id}/purchase_history/{card_uuid}", get(purchase_history))
        .api_route("/cards/{id}/purchase_history", get(all_purchase_history))
        .api_route("/cards/{id}/purchase_history_entry/{entry_id}", delete(delete_purchase_entry).patch(update_purchase_entry))
        .api_route("/cards/{id}/value_breakdown", get(collection_value_breakdown))
        .api_route("/cards/{id}/value_history", get(value::value_history))
        .api_route("/cards/{id}/value_cards", get(value::value_cards))
        .api_route("/price_history/{provider}/{card_uuid}", get(price_history))
        .route("/import", axum::routing::post(import))
        .route("/export/{id}", axum::routing::get(export).post(export_layout))
        .api_route("/csv_layouts", get(csv_layouts))
}

/// A shared deck's card list, in the same merged shape as a shared collection's.
///
/// Decks are bounded, so this reads the whole list and pages in memory. Rows are merged per
/// `(uuid, finish, board)` and each carries the board it sits on, so a shared deck reads as the
/// deck does rather than as one undifferentiated pile.
async fn public_deck_cards(
    state: &GathersState,
    deck: &String,
    query: &CollectionCardsQuery,
    offset: usize,
    limit: usize,
) -> Result<(Vec<serde_json::Value>, usize), ApiError> {
    let rows = {
        let storage = &state.1.lock().await.storage;
        storage
            .deck(deck)
            .cards()
            .await
            .map_err(|e| crate::storage_error("Failed to get cards from deck", e))?
    };

    let wanted: Vec<String> = if let Some(p) = query.provider.clone() {
        vec![p]
    } else {
        query.providers
            .as_deref()
            .map(|s| s.split(',').map(str::to_string).collect())
            .unwrap_or_default()
    };
    let enabled_plugins = enabled_plugin_providers(state).await;

    let mut rows: Vec<_> = rows
        .into_iter()
        // Filtered before the total is taken, matching the collection count query: a page that
        // served fewer rows than it claimed would paginate into nothing.
        .filter(|r| !r.provider.starts_with("plugin-") || enabled_plugins.contains(&r.provider))
        .filter(|r| wanted.is_empty() || wanted.contains(&r.provider))
        .collect();

    // Board is part of the key, so a shared deck shows its mainboard and sideboard apart as the
    // deck view does, rather than folding them into one list
    rows.sort_by(|a, b| (&a.board, &a.uuid, &a.finish).cmp(&(&b.board, &b.uuid, &b.finish)));
    let mut merged: Vec<models::DeckCard> = Vec::new();
    for row in rows {
        match merged.last_mut() {
            Some(prev)
                if prev.uuid == row.uuid && prev.finish == row.finish && prev.board == row.board =>
            {
                prev.quantity = prev.quantity.saturating_add(row.quantity);
                prev.want_quantity = prev.want_quantity.saturating_add(row.want_quantity);
            }
            _ => merged.push(row),
        }
    }

    // Sorted after merging, so a database ORDER BY would have ordered the wrong rows.
    // Matched exhaustively: a sort field added later should fail to compile here rather than
    // be accepted and silently ignored.
    if let Some(field) = &query.sort_by {
        match field {
            APICollectionSortField::TimeAdded => {
                merged.sort_by(|a, b| a.time_added.cmp(&b.time_added))
            }
            APICollectionSortField::Quantity => merged.sort_by_key(|r| r.quantity),
            APICollectionSortField::Provider => merged.sort_by(|a, b| a.provider.cmp(&b.provider)),
            APICollectionSortField::WantQuantity => merged.sort_by_key(|r| r.want_quantity),
        }
        if query.sort_order == Some(APISortOrder::Desc) {
            merged.reverse();
        }
    }

    let total = merged.len();
    let page: Vec<_> = merged.into_iter().skip(offset).take(limit).collect();

    let mut ids_by_provider: HashMap<String, Vec<String>> = HashMap::new();
    for row in &page {
        ids_by_provider.entry(row.provider.clone()).or_default().push(row.uuid.clone());
    }
    let card_data = hydrate_collectibles(state, &ids_by_provider).await;

    let cards = page
        .into_iter()
        .map(|row| {
            let mut obj = card_data
                .get(&row.uuid)
                .map(card_to_public_json)
                .unwrap_or_default();
            let time_added = DateTime::parse_from_rfc3339(&row.time_added)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            obj.insert("id".to_string(), serde_json::Value::String(row.uuid));
            obj.insert("finish".to_string(), serde_json::Value::String(row.finish));
            obj.insert("quantity".to_string(), serde_json::Value::from(row.quantity));
            obj.insert(
                "wantQuantity".to_string(),
                serde_json::Value::from(row.want_quantity),
            );
            // The board a row sits on, which a plain collection has no equivalent of; the shared
            // page groups by it when it is there
            obj.insert("board".to_string(), serde_json::Value::String(row.board));
            obj.insert("collectionId".to_string(), serde_json::Value::String(deck.clone()));
            obj.insert(
                "timeAdded".to_string(),
                serde_json::Value::String(time_added.to_rfc3339()),
            );
            obj.insert("provider".to_string(), serde_json::Value::String(row.provider));
            serde_json::Value::Object(obj)
        })
        .collect();

    Ok((cards, total))
}

/// Routes for read-only, shareable collection links. Distinct from
/// `collection_routes` (mounted separately, under `/api/share`) so that a
/// reverse proxy can carve out an auth exception for exactly this prefix
/// (plus the matching `/share` webui2 page) without exposing any of the
/// collection-editing endpoints.
///
/// A collection is reachable here only via an opaque share `token` that the
/// owner explicitly minted (see the `/share` management endpoints on
/// `collection_routes`) and can revoke at any time — knowing the collection's
/// name grants no access.
pub fn public_collection_routes() -> ApiRouter<GathersState> {
    /// One page of full card data for a collection, merging entry metadata
    /// (quantity, provider, ...) with full card details in a single response
    /// so a shared link doesn't need per-card follow-up requests.
    async fn get_public_cards(
        State(state): State<GathersState>,
        Path(token): Path<String>,
        Query(query): Query<CollectionCardsQuery>,
    ) -> Result<Json<PublicCollectionPage>, ApiError> {
        let collection_id = state
            .1
            .lock()
            .await
            .storage
            .resolve_share_link(&token)
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorPayload {
                        error: format!("Failed to resolve share link. {e}"),
                    }),
                )
            })?
            .ok_or_else(|| {
                (
                    StatusCode::NOT_FOUND,
                    Json(ErrorPayload {
                        error: "This share link is invalid or has been revoked.".to_string(),
                    }),
                )
            })?;

        // A deck's cards live in `deck_cards`, so the collection queries below would report an
        // empty page for one; serve the deck list instead
        let kind = {
            let storage = &state.1.lock().await.storage;
            storage
                .get_collection_kind(&collection_id)
                .await
                .map_err(|e| crate::storage_error("Failed to verify collection", e))?
        };
        if kind == Some(models::CollectionKind::Deck) {
            let limit = query.limit.min(crate::MAX_PAGE_SIZE);
            let (cards, total) =
                public_deck_cards(&state, &collection_id, &query, query.offset, limit).await?;
            return Ok(Json(PublicCollectionPage { cards, total }));
        }

        let enabled_plugins = enabled_plugin_providers(&state).await;
        let collection_params = CollectionCardsParams {
            offset: query.offset,
            limit: query.limit.min(crate::MAX_PAGE_SIZE),
            sort_by: query.sort_by.map(persistence::CollectionSortField::from),
            sort_order: query.sort_order.map(models::filters::SortOrder::from),
            provider: query.provider.clone(),
            providers: query.providers
                .as_deref()
                .map(|s| s.split(',').map(str::to_string).collect())
                .unwrap_or_default(),
            enabled_plugin_providers: Some(enabled_plugins.clone()),
        };

        let entries = state
            .1
            .lock()
            .await
            .storage
            .get_cards_in_collection_paginated(&collection_id, collection_params)
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorPayload {
                        error: format!("Failed to get cards from collection. {e}"),
                    }),
                )
            })?;

        let providers: Vec<String> = if let Some(p) = query.provider.clone() {
            vec![p]
        } else {
            query.providers
                .as_deref()
                .map(|s| s.split(',').map(str::to_string).collect())
                .unwrap_or_default()
        };
        let total = state
            .1
            .lock()
            .await
            .storage
            .get_cards_in_collection_count(collection_id.clone(), &providers, Some(&enabled_plugins))
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorPayload {
                        error: format!("Failed to get card count for collection. {e}"),
                    }),
                )
            })?;

        let mut ids_by_provider: HashMap<String, Vec<String>> = HashMap::new();
        for entry in &entries {
            ids_by_provider.entry(entry.provider.clone()).or_default().push(entry.uuid.clone());
        }

        let card_data = hydrate_collectibles(&state, &ids_by_provider).await;

        // A plugin provider that's since been disabled/removed can't be
        // hydrated — such a card shouldn't show up on a shared page any
        // more than in the owner's own collection view.
        let cards = entries
            .into_iter()
            .filter(|entry| {
                !entry.provider.starts_with("plugin-") || card_data.contains_key(&entry.uuid)
            })
            .map(|entry| {
                let mut obj = card_data
                    .get(&entry.uuid)
                    .map(card_to_public_json)
                    .unwrap_or_default();
                let time_added = DateTime::parse_from_rfc3339(&entry.time_added)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now());
                obj.insert("id".to_string(), serde_json::Value::String(entry.uuid));
                obj.insert("finish".to_string(), serde_json::Value::String(entry.finish));
                obj.insert("quantity".to_string(), serde_json::Value::from(entry.quantity));
                obj.insert("wantQuantity".to_string(), serde_json::Value::from(entry.want_quantity));
                obj.insert(
                    "collectionId".to_string(),
                    serde_json::Value::String(collection_id.clone()),
                );
                obj.insert(
                    "timeAdded".to_string(),
                    serde_json::Value::String(time_added.to_rfc3339()),
                );
                obj.insert("provider".to_string(), serde_json::Value::String(entry.provider));
                serde_json::Value::Object(obj)
            })
            .collect();

        Ok(Json(PublicCollectionPage { cards, total }))
    }

    ApiRouter::new().api_route("/{token}", get(get_public_cards))
}

#[cfg(test)]
mod value_breakdown_tests {
    use super::*;

    fn card(uuid: &str, finish: &str, quantity: i32, want_quantity: i32) -> models::CollectionCard {
        models::CollectionCard {
            uuid: uuid.to_string(),
            finish: finish.to_string(),
            quantity,
            want_quantity,
            time_added: "2024-01-01T00:00:00Z".to_string(),
            collection: "c1".to_string(),
            provider: "mtg".to_string(),
        }
    }

    fn usd(normal: f64, foil: f64) -> UnitPrices {
        priced(normal, foil, "USD")
    }

    fn priced(normal: f64, foil: f64, currency: &str) -> UnitPrices {
        UnitPrices { normal, foil, currency: currency.to_string() }
    }

    /// Totals for one currency; panics if it's missing.
    fn cur<'a>(b: &'a collections_models::CollectionValueBreakdown, code: &str) -> &'a collections_models::CurrencyValue {
        b.currencies.iter().find(|c| c.currency == code).expect("currency present")
    }

    #[test]
    fn wanted_value_sums_price_times_want_quantity() {
        let cards = vec![card("a", "", 0, 3)];
        let unit_prices = HashMap::from([("a".to_string(), usd(2.5, 4.0))]);
        let purchase_totals = HashMap::new();

        let breakdown = compute_value_breakdown(&cards, &unit_prices, &purchase_totals);

        assert_eq!(cur(&breakdown, "USD").wanted_value, 7.5);
        // Wanted-only entries aren't owned, so they don't affect owned totals.
        assert_eq!(cur(&breakdown, "USD").total_value, 0.0);
        assert_eq!(breakdown.total_count, 0);
        assert_eq!(breakdown.priced_count, 0);
    }

    #[test]
    fn wanted_value_excluded_from_owned_totals_when_also_owned() {
        // Owned 2 normal, wants 5 more on top of what's owned.
        let cards = vec![card("a", "", 2, 5)];
        let unit_prices = HashMap::from([("a".to_string(), usd(1.0, 1.0))]);
        let purchase_totals = HashMap::new();

        let breakdown = compute_value_breakdown(&cards, &unit_prices, &purchase_totals);

        assert_eq!(cur(&breakdown, "USD").total_value, 2.0);
        assert_eq!(cur(&breakdown, "USD").wanted_value, 5.0);
        assert_eq!(breakdown.total_count, 1);
        assert_eq!(breakdown.priced_count, 1);
    }

    #[test]
    fn wanted_foil_copy_is_priced_as_foil() {
        // A deck can want a foil copy specifically; a collection only wants on the "" row
        let cards = vec![card("a", "foil", 0, 2)];
        let unit_prices = HashMap::from([("a".to_string(), usd(1.0, 6.0))]);
        let purchase_totals = HashMap::new();

        let breakdown = compute_value_breakdown(&cards, &unit_prices, &purchase_totals);

        assert_eq!(cur(&breakdown, "USD").wanted_value, 12.0);
    }

    #[test]
    fn zero_want_quantity_contributes_nothing() {
        let cards = vec![card("a", "", 1, 0)];
        let unit_prices = HashMap::from([("a".to_string(), usd(3.0, 3.0))]);
        let purchase_totals = HashMap::new();

        let breakdown = compute_value_breakdown(&cards, &unit_prices, &purchase_totals);

        assert!(breakdown.currencies.iter().all(|c| c.wanted_value == 0.0));
    }

    #[test]
    fn missing_price_excludes_card_from_wanted_value() {
        let cards = vec![card("a", "", 0, 4)];
        let unit_prices = HashMap::new();
        let purchase_totals = HashMap::new();

        let breakdown = compute_value_breakdown(&cards, &unit_prices, &purchase_totals);

        assert!(breakdown.currencies.iter().all(|c| c.wanted_value == 0.0));
    }

    #[test]
    fn multiple_wanted_cards_sum_together() {
        let cards = vec![card("a", "", 0, 2), card("b", "", 1, 1)];
        let unit_prices = HashMap::from([
            ("a".to_string(), usd(10.0, 10.0)),
            ("b".to_string(), usd(5.0, 5.0)),
        ]);
        let purchase_totals = HashMap::new();

        let breakdown = compute_value_breakdown(&cards, &unit_prices, &purchase_totals);

        // a: 2 * 10.0 = 20.0, b: 1 * 5.0 = 5.0
        assert_eq!(cur(&breakdown, "USD").wanted_value, 25.0);
    }

    #[test]
    fn foil_finish_uses_foil_unit_price() {
        let cards = vec![card("a", "foil", 2, 0)];
        let unit_prices = HashMap::from([("a".to_string(), usd(1.0, 9.0))]);
        let purchase_totals = HashMap::new();

        let breakdown = compute_value_breakdown(&cards, &unit_prices, &purchase_totals);

        assert_eq!(cur(&breakdown, "USD").total_value, 18.0);
    }

    #[test]
    fn totals_split_per_currency_without_double_counting() {
        let cards = vec![card("a", "", 2, 0), card("b", "foil", 1, 0), card("c", "", 3, 1)];
        let unit_prices = HashMap::from([
            ("a".to_string(), priced(1.5, 4.0, "EUR")),
            ("b".to_string(), usd(2.0, 7.0)),
            ("c".to_string(), priced(1.0, 1.0, "EUR")),
        ]);
        let purchase_totals = HashMap::new();

        let breakdown = compute_value_breakdown(&cards, &unit_prices, &purchase_totals);

        assert_eq!(breakdown.currencies.len(), 2);
        let eur = cur(&breakdown, "EUR");
        assert_eq!(eur.total_value, 6.0);
        assert_eq!(eur.wanted_value, 1.0);
        assert_eq!(eur.priced_count, 2);
        let usd_totals = cur(&breakdown, "USD");
        assert_eq!(usd_totals.total_value, 7.0);
        assert_eq!(usd_totals.priced_count, 1);
        assert_eq!(breakdown.priced_count, 3);
        // Largest total first.
        assert_eq!(breakdown.currencies[0].currency, "USD");
    }

    #[test]
    fn profit_books_cost_in_purchase_currency() {
        // 3 owned, valued at $10 each; 2 bought for €6 each, 1 for $4.
        let cards = vec![card("a", "", 3, 0)];
        let unit_prices = HashMap::from([("a".to_string(), usd(10.0, 10.0))]);
        let summary = |currency: &str, total_paid: f64, quantity: i32| persistence::PurchaseSummary {
            currency: currency.to_string(),
            total_paid,
            quantity,
        };
        let purchase_totals = HashMap::from([(
            ("a".to_string(), String::new()),
            vec![summary("EUR", 12.0, 2), summary("USD", 4.0, 1)],
        )]);

        let breakdown = compute_value_breakdown(&cards, &unit_prices, &purchase_totals);

        let usd_totals = cur(&breakdown, "USD");
        assert_eq!(usd_totals.total_value, 30.0);
        assert_eq!(usd_totals.profit, 26.0); // $30 value - $4 paid
        assert_eq!(usd_totals.untracked_value, 0.0);
        let eur = cur(&breakdown, "EUR");
        assert_eq!(eur.total_value, 0.0);
        assert_eq!(eur.profit, -12.0); // €12 paid
    }

    #[test]
    fn profit_scales_cost_when_fewer_copies_owned_than_recorded() {
        let cards = vec![card("a", "", 1, 0)];
        let unit_prices = HashMap::from([("a".to_string(), usd(10.0, 10.0))]);
        let purchase_totals = HashMap::from([(
            ("a".to_string(), String::new()),
            vec![persistence::PurchaseSummary { currency: "USD".to_string(), total_paid: 8.0, quantity: 2 }],
        )]);

        let breakdown = compute_value_breakdown(&cards, &unit_prices, &purchase_totals);

        assert_eq!(cur(&breakdown, "USD").profit, 6.0); // $10 - half of $8
    }

    #[test]
    fn price_sort_uses_each_finish_and_puts_unpriced_last() {
        use collections_models::{APISortField, APISortOrder};
        let cards = [card("a", "", 1, 0), card("a", "foil", 1, 0), card("b", "", 1, 0), card("u", "", 1, 0), card("z", "", 1, 0)];
        let unit_prices = HashMap::from([
            ("a".to_string(), usd(2.0, 9.0)),
            ("b".to_string(), usd(5.0, 5.0)),
            // A zero price isn't a price.
            ("z".to_string(), usd(0.0, 0.0)),
        ]);
        let sorted = |order: APISortOrder| {
            let mut rows: Vec<&models::CollectionCard> = cards.iter().collect();
            sort_collection_cards(&mut rows, &HashMap::new(), &Some(APISortField::Price), &Some(order), &unit_prices);
            rows.iter().map(|c| format!("{}{}", c.uuid, c.finish)).collect::<Vec<_>>()
        };

        assert_eq!(sorted(APISortOrder::Asc), vec!["a", "b", "afoil", "u", "z"]);
        assert_eq!(sorted(APISortOrder::Desc), vec!["afoil", "b", "a", "u", "z"]);
    }

    #[test]
    fn preferred_unit_prices_without_cardmarket_uses_cheapest_retailer() {
        let rp = |normal: f64| models::RetailerPrices { normal: None, foil: Some(normal), currency: "USD".to_string(), date: None };
        let prices = models::CardPrices {
            uuid: "a".to_string(),
            paper: HashMap::from([
                ("manapool".to_string(), rp(8.79)),
                ("tcgplayer".to_string(), rp(7.76)),
                ("cardkingdom".to_string(), rp(9.99)),
            ]),
        };

        assert_eq!(preferred_unit_prices(&prices, &pref("EUR", &[])), Some(usd(7.76, 7.76)));
    }

    #[test]
    fn preferred_unit_prices_prefers_cardmarket_currency() {
        let prices = models::CardPrices {
            uuid: "a".to_string(),
            paper: HashMap::from([
                (
                    "tcgplayer".to_string(),
                    models::RetailerPrices { normal: Some(1.0), foil: None, currency: "USD".to_string(), date: None },
                ),
                (
                    "cardmarket".to_string(),
                    models::RetailerPrices { normal: Some(0.8), foil: Some(2.0), currency: "EUR".to_string(), date: None },
                ),
            ]),
        };

        assert_eq!(preferred_unit_prices(&prices, &pref("EUR", &[])), Some(priced(0.8, 2.0, "EUR")));
        // USD preferred: the USD retailer wins over cardmarket.
        assert_eq!(preferred_unit_prices(&prices, &pref("USD", &[])), Some(usd(1.0, 1.0)));
        // A currency nobody lists in falls back to cardmarket.
        assert_eq!(preferred_unit_prices(&prices, &pref("GBP", &[])), Some(priced(0.8, 2.0, "EUR")));
    }

    fn pref(currency: &str, priority: &[&str]) -> PricePreference {
        PricePreference {
            currency: currency.to_string(),
            priority: priority.iter().map(|p| p.to_string()).collect(),
        }
    }

    #[test]
    fn preferred_retailer_follows_the_priority_list_down_to_the_first_listed() {
        let rp = |normal: Option<f64>, currency: &str| models::RetailerPrices {
            normal,
            foil: None,
            currency: currency.to_string(),
            date: None,
        };
        let prices = models::CardPrices {
            uuid: "a".to_string(),
            paper: HashMap::from([
                ("cardmarket".to_string(), rp(Some(0.8), "EUR")),
                ("tcgplayer".to_string(), rp(Some(1.0), "USD")),
                ("cardkingdom".to_string(), rp(None, "USD")),
                ("cardsphere".to_string(), rp(Some(1.2), "USD")),
            ]),
        };
        let chosen = |currency: &str, priority: &[&str]| {
            preferred_retailer(&prices, &pref(currency, priority)).map(|(k, _)| k.as_str())
        };

        assert_eq!(chosen("EUR", &["tcgplayer", "cardmarket"]), Some("tcgplayer"));
        // Missing, or listed without a price: on to the next choice.
        assert_eq!(chosen("EUR", &["manapool", "cardkingdom", "cardsphere"]), Some("cardsphere"));
        // Case doesn't matter.
        assert_eq!(chosen("EUR", &["TCGplayer"]), Some("tcgplayer"));
        // None of them: the automatic choice.
        assert_eq!(chosen("EUR", &["manapool"]), Some("cardmarket"));
        assert_eq!(chosen("USD", &[]), Some("tcgplayer"));
    }
}

#[cfg(test)]
mod collection_guard_tests {
    use super::*;
    use models::CollectionKind;
    use persistence::SQLitePersistenceSystem;

    async fn storage_with(name: &str, kind: CollectionKind) -> PersistenceSystem {
        let mut storage = PersistenceSystem::SQLitePersistenceSystem(
            SQLitePersistenceSystem::new(true, None).unwrap(),
        );
        storage.add_collection(name.to_string(), kind).await.unwrap();
        storage
    }

    #[tokio::test]
    async fn accepts_a_collection() {
        let storage = storage_with("Binder", CollectionKind::Collection).await;
        assert!(validate_collection(&storage, &"Binder".to_string()).await.is_ok());
    }

    #[tokio::test]
    async fn rejects_an_unknown_collection() {
        let storage = storage_with("Binder", CollectionKind::Collection).await;
        let err = validate_collection(&storage, &"nope".to_string())
            .await
            .expect_err("no such collection");
        assert!(err.1.error.contains("not found"), "{}", err.1.error);
    }

    /// The card-mutation endpoints all funnel through here, so this is what keeps a deck name
    /// from writing an orphaned row into `cards`.
    #[tokio::test]
    async fn rejects_a_deck_and_points_at_the_deck_endpoint() {
        let storage = storage_with("Burn", CollectionKind::Deck).await;
        let err = validate_collection(&storage, &"Burn".to_string())
            .await
            .expect_err("a deck's cards do not live in `cards`");
        assert!(err.1.error.contains("is a deck"), "{}", err.1.error);
        assert!(err.1.error.contains("/api/deck/Burn/cards"), "{}", err.1.error);
    }

    /// `move_to` sends cards straight to `move_cards_between_collections`, which writes rows into
    /// `cards` keyed by the destination name. A deck's contents are read from `deck_cards`, so
    /// without this guard the cards would leave the source collection and be visible nowhere.
    #[tokio::test]
    async fn moving_cards_into_a_deck_is_refused() {
        let storage = storage_with("Burn", CollectionKind::Deck).await;

        let err = validate_collection(&storage, &"Burn".to_string())
            .await
            .expect_err("a deck cannot receive moved cards");

        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(err.1.error.contains("is a deck"), "{}", err.1.error);
    }

    #[tokio::test]
    async fn moving_cards_into_a_collection_is_allowed() {
        let storage = storage_with("Binder", CollectionKind::Collection).await;
        assert!(
            validate_collection(&storage, &"Binder".to_string())
                .await
                .is_ok()
        );
    }
}

#[cfg(test)]
mod finish_filter_tests {
    use super::*;

    fn filters(finishes: &[&str]) -> APICardSearchFilters {
        APICardSearchFilters {
            finishes: Some(finishes.iter().map(|f| f.to_string()).collect()),
            ..Default::default()
        }
    }

    fn magic(foil_style: Option<&str>) -> AnyCollectible {
        AnyCollectible::Known(Card::Magic(models::MagicCard {
            foil_style: foil_style.map(String::from),
            ..Default::default()
        }))
    }

    #[test]
    fn entries_match_by_their_own_finish() {
        let surge = magic(Some("Surge Foil"));
        assert!(matches_entry_finish("foil", &surge, &filters(&["surge foil"])));
        assert!(!matches_entry_finish("foil", &surge, &filters(&["Foil"])));
        // The nonfoil copy of a printing whose foil is a surge foil is just normal.
        assert!(matches_entry_finish("", &surge, &filters(&["Normal"])));
        assert!(!matches_entry_finish("", &surge, &filters(&["Surge Foil"])));

        let plain = magic(None);
        assert!(matches_entry_finish("foil", &plain, &filters(&["Foil"])));
        assert!(matches_entry_finish("etched", &plain, &filters(&["Etched", "Foil"])));
        assert!(matches_entry_finish("foil", &plain, &APICardSearchFilters::default()));
    }
}
