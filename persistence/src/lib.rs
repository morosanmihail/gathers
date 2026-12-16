mod csv_models;
mod import_export;
mod sqlite;

use enum_dispatch::enum_dispatch;
use models::CardID;
use models::CollectionCard;
use models::{CardAvailability, CollectionKind, DeckBoard, DeckCard, DeckMeta};
use models::CollectionID;
use models::filters::SortOrder;

pub use crate::csv_models::{CsvColumn, CsvField, CsvImportUse, CsvLayout, CsvPreset};
pub use crate::sqlite::{
    SQLitePersistenceSystem, default_price_history_path, latest_price_history_schema_version,
    latest_storage_schema_version,
};

/// Errors caused by the request rather than by storage itself, so callers
/// can tell "you asked for something invalid" apart from a database failure
/// (e.g. to answer 4xx instead of 500). Returned inside an `eyre::Report`;
/// recover it with `report.downcast_ref::<PersistenceError>()`.
#[derive(Debug, Clone, PartialEq)]
pub enum PersistenceError {
    CollectionNotFound(CollectionID),
    CollectionExists(CollectionID),
    /// The collection is protected (the default collection) and can only be
    /// emptied into another collection, never deleted.
    CollectionNotRemovable(CollectionID),
    InvalidInput(String),
}

impl std::fmt::Display for PersistenceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CollectionNotFound(name) => write!(f, "Collection '{name}' not found"),
            Self::CollectionExists(name) => write!(f, "Collection '{name}' already exists"),
            Self::CollectionNotRemovable(name) => write!(
                f,
                "Collection '{name}' is the default collection and can't be deleted; move its cards to another collection instead"
            ),
            Self::InvalidInput(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for PersistenceError {}

/// Largest per-unit price accepted for a purchase. Far above any real card,
/// but low enough that totals over many copies stay finite.
pub const MAX_UNIT_PRICE: f64 = 1_000_000_000.0;

/// Checks a per-unit purchase price is a real, non-negative amount no larger
/// than `MAX_UNIT_PRICE`.
pub fn validate_price(price: f64) -> Result<(), String> {
    if price.is_finite() && (0.0..=MAX_UNIT_PRICE).contains(&price) {
        Ok(())
    } else {
        Err(format!("Price must be between 0 and {MAX_UNIT_PRICE}"))
    }
}

/// Checks a currency is a 3-letter uppercase ISO 4217 code like "EUR".
pub fn validate_currency(currency: &str) -> Result<(), String> {
    if currency.len() == 3 && currency.chars().all(|c| c.is_ascii_uppercase()) {
        Ok(())
    } else {
        Err(format!("Currency must be a 3-letter ISO 4217 code like EUR or USD, got '{currency}'"))
    }
}

/// A collection's name plus whether it may be deleted.
#[derive(Debug, Clone, PartialEq)]
pub struct CollectionInfo {
    pub name: CollectionID,
    pub removable: bool,
    /// Whether this holds owned cards or is a deck list.
    pub kind: CollectionKind,
}

#[derive(Debug, Default, Clone)]
pub enum CollectionSortField {
    #[default]
    TimeAdded,
    /// Sorts by each row's own `quantity` — since a row is now one
    /// specific `finish` of a card (see `models::CollectionCard`), this
    /// applies per finish rather than to a single fixed "normal" bucket.
    Quantity,
    WantQuantity,
    Provider,
}

#[derive(Debug, Default, Clone)]
pub struct CollectionCardsParams {
    pub offset: usize,
    pub limit: usize,
    pub sort_by: Option<CollectionSortField>,
    pub sort_order: Option<SortOrder>,
    /// Filter to exactly one provider.
    pub provider: Option<String>,
    /// Filter to any of these providers (ignored if `provider` is set).
    pub providers: Vec<String>,
    /// Hides rows from plugins that aren't currently enabled. `Some(list)`
    /// keeps only plugin rows (`plugin-*` providers) whose provider is in
    /// `list` — pass the enabled plugins' providers, so an empty list hides
    /// every plugin row. `None` applies no such restriction. Non-plugin
    /// rows are never affected.
    pub enabled_plugin_providers: Option<Vec<String>>,
}

impl CollectionCardsParams {
    pub fn new(offset: usize, limit: usize) -> Self {
        Self {
            offset,
            limit,
            sort_by: None,
            sort_order: None,
            provider: None,
            providers: vec![],
            enabled_plugin_providers: None,
        }
    }
}

#[enum_dispatch]
#[derive(Debug, Clone)]
pub enum PersistenceSystem {
    SQLitePersistenceSystem,
}

#[enum_dispatch(PersistenceSystem)]
pub trait PersistenceSystemTrait {
    fn add_collection(
        &mut self,
        name: CollectionID,
        kind: CollectionKind,
    ) -> impl std::future::Future<Output = eyre::Result<String>>;

    /// Deletes a collection along with its cards, purchase history and share
    /// links — or, with `move_to`, first merges its cards and purchase
    /// history into that collection. The default collection can't be
    /// deleted: with `move_to` it's emptied into the target and kept,
    /// without it this fails with `PersistenceError::CollectionNotRemovable`
    /// and nothing changes.
    fn remove_collection(
        &mut self,
        name: &CollectionID,
        move_to: Option<CollectionID>,
    ) -> impl std::future::Future<Output = eyre::Result<CollectionID>>;

    /// Renames a collection, carrying its cards, purchase history and share
    /// links over. Fails with `CollectionNotFound` / `CollectionExists`.
    fn rename_collection(
        &mut self,
        old_name: &CollectionID,
        new_name: &CollectionID,
    ) -> impl std::future::Future<Output = eyre::Result<()>>;

    fn list_collections(
        &self,
        filter: Option<String>,
    ) -> impl std::future::Future<Output = eyre::Result<Vec<CollectionID>>>;

    /// Whether a collection is a plain collection or a deck, or `None` if there is no such
    /// collection.
    ///
    /// Callers that mutate a collection's cards should check this: a deck's cards live in a
    /// separate table, so writing to `cards` under a deck's name would create orphaned rows.
    fn get_collection_kind(
        &self,
        name: &CollectionID,
    ) -> impl std::future::Future<Output = eyre::Result<Option<CollectionKind>>>;

    /// Converts a collection to a deck or back, carrying its cards across to the other table.
    ///
    /// Converting to a deck puts everything on the first default board; converting back collapses
    /// the boards into one pile, since a collection has no zones. Build state is dropped on the
    /// way back, a collection never being assembled.
    ///
    /// `false` if there is no such collection.
    fn set_collection_kind(
        &mut self,
        name: &CollectionID,
        kind: CollectionKind,
    ) -> impl std::future::Future<Output = eyre::Result<bool>>;

    /// Every `(uuid, provider)` that appears in a collection or a deck, so a caller with access to
    /// card names can work out which stored printings are the same card as the one being asked
    /// about.
    fn uuids_in_use(
        &self,
    ) -> impl std::future::Future<Output = eyre::Result<Vec<(CardID, String)>>>;

    /// Where the copies of each requested card currently are.
    ///
    /// How many are owned, how many are committed to *built* decks, and which decks those are.
    /// Over-commitment is reported, never prevented.
    fn card_availability(
        &self,
        uuids: &[CardID],
    ) -> impl std::future::Future<Output = eyre::Result<Vec<CardAvailability>>>;

    fn list_collection_info(
        &self,
    ) -> impl std::future::Future<Output = eyre::Result<Vec<CollectionInfo>>>;

    fn get_cards_in_collection_count(
        &self,
        collection_id: CollectionID,
        providers: &[String],
        enabled_plugin_providers: Option<&[String]>,
    ) -> impl std::future::Future<Output = eyre::Result<usize>>;

    fn add_card_to_collection(
        &mut self,
        collection_id: &CollectionID,
        card_uuid: &CardID,
        finish: &str,
        quantity: i32,
        time_added: &str,
        provider: &str,
    ) -> impl std::future::Future<Output = eyre::Result<CollectionCard>>;

    fn add_cards_to_collection(
        &mut self,
        collection_id: &CollectionID,
        cards: &[CollectionCard],
    ) -> impl std::future::Future<Output = eyre::Result<Vec<CollectionCard>>>;

    fn get_cards_in_collection_paginated(
        &self,
        collection_id: &CollectionID,
        params: CollectionCardsParams,
    ) -> impl std::future::Future<Output = eyre::Result<Vec<CollectionCard>>>;

    /// Adjusts (by delta, floored at 0) the quantity of a card the owner wants
    /// to acquire in a collection. Same delta model as `add_card_to_collection`,
    /// and works even if the card isn't owned yet (a wishlist entry).
    fn adjust_want_quantity(
        &mut self,
        collection_id: &CollectionID,
        card_uuid: &CardID,
        delta: i32,
        provider: &str,
    ) -> impl std::future::Future<Output = eyre::Result<CollectionCard>>;

    /// Moves each entry's `quantity`/`want_quantity` of that card+finish from
    /// its `collection` to `to_collection_id`. Only what the source actually
    /// holds is moved — a larger (or negative) request is clamped to it — so
    /// a move can never create cards. The destination must exist
    /// (`CollectionNotFound` otherwise).
    fn move_cards_between_collections(
        &mut self,
        cards: &[CollectionCard],
        to_collection_id: CollectionID,
    ) -> impl std::future::Future<Output = eyre::Result<()>>;

    fn record_purchase(
        &mut self,
        collection_id: &CollectionID,
        card_uuid: &CardID,
        finish: &str,
        quantity: i32,
        price_per_unit: Option<f64>,
        currency: &str,
        provider: &str,
        recorded_at: &str,
    ) -> impl std::future::Future<Output = eyre::Result<()>>;

    fn get_purchase_history(
        &self,
        collection_id: &CollectionID,
        card_uuid: &CardID,
    ) -> impl std::future::Future<Output = eyre::Result<Vec<PurchaseHistoryEntry>>>;

    fn get_all_purchase_history(
        &self,
        collection_id: &CollectionID,
    ) -> impl std::future::Future<Output = eyre::Result<Vec<PurchaseHistoryEntry>>>;

    /// Keyed by `(card_uuid, finish)` — each finish of a card has its own
    /// cost basis, one summary per currency it was bought in.
    fn get_collection_purchase_totals(
        &self,
        collection_id: &CollectionID,
    ) -> impl std::future::Future<Output = eyre::Result<std::collections::HashMap<(CardID, String), Vec<PurchaseSummary>>>>;

    fn delete_purchase_entry(
        &mut self,
        collection_id: &CollectionID,
        entry_id: i64,
    ) -> impl std::future::Future<Output = eyre::Result<bool>>;

    /// The entry's `finish` is fixed at creation and can't be changed here
    /// — only how many copies (of that same finish), at what price and, when
    /// `currency` is given, in which currency.
    fn update_purchase_entry(
        &mut self,
        collection_id: &CollectionID,
        entry_id: i64,
        quantity: i32,
        price_per_unit: Option<f64>,
        currency: Option<&str>,
    ) -> impl std::future::Future<Output = eyre::Result<UpdateEntryResult>>;

    /// Explicitly grants read-only public access to a collection by minting
    /// a new, unguessable share token. This is the only way a collection
    /// becomes reachable through the public share endpoint.
    fn create_share_link(
        &mut self,
        collection_id: &CollectionID,
    ) -> impl std::future::Future<Output = eyre::Result<ShareLink>>;

    fn list_share_links(
        &self,
        collection_id: &CollectionID,
    ) -> impl std::future::Future<Output = eyre::Result<Vec<ShareLink>>>;

    /// Invalidates a share link. Returns `false` if the token didn't exist
    /// (or belonged to a different collection).
    fn revoke_share_link(
        &mut self,
        collection_id: &CollectionID,
        token: &str,
    ) -> impl std::future::Future<Output = eyre::Result<bool>>;

    /// Resolves a share token to its collection id, if the token is valid
    /// (exists and hasn't been revoked).
    fn resolve_share_link(
        &self,
        token: &str,
    ) -> impl std::future::Future<Output = eyre::Result<Option<CollectionID>>>;

    /// Whether price history is being kept (see
    /// `SQLitePersistenceSystem::enable_price_history`). When it isn't, the
    /// other price history methods do nothing and return nothing.
    fn price_history_enabled(&self) -> bool;

    /// Every distinct card, in any collection or deck, stored under
    /// `provider` — owned or only wanted.
    fn tracked_card_uuids(
        &self,
        provider: &str,
    ) -> impl std::future::Future<Output = eyre::Result<Vec<CardID>>>;

    /// Whether any prices have been recorded for `provider` yet.
    fn has_price_history(
        &self,
        provider: &str,
    ) -> impl std::future::Future<Output = eyre::Result<bool>>;

    /// Stores `prices`, each under its own `recorded_on` day, replacing
    /// anything already recorded for the same card, retailer, finish and
    /// day. Non-finite and non-positive prices are skipped. Returns how many
    /// prices were written.
    fn record_prices(
        &mut self,
        provider: &str,
        prices: &[PricePoint],
    ) -> impl std::future::Future<Output = eyre::Result<usize>>;

    /// A card's recorded prices, oldest first.
    fn get_price_history(
        &self,
        provider: &str,
        card_uuid: &CardID,
    ) -> impl std::future::Future<Output = eyre::Result<Vec<PriceHistoryEntry>>>;

    /// Recorded prices of many cards at once, each from a single retailer:
    /// `retailers` maps a card's uuid to the retailer to read. Cards with no
    /// history are left out. Each card's prices are oldest first.
    fn get_retailer_price_histories(
        &self,
        provider: &str,
        retailers: &std::collections::HashMap<CardID, String>,
    ) -> impl std::future::Future<Output = eyre::Result<std::collections::HashMap<CardID, Vec<DailyPrice>>>>;
}

/// One finish of a card's price on a given day, from a retailer the caller
/// already knows (see `PersistenceSystemTrait::get_retailer_price_histories`).
#[derive(Debug, Clone, PartialEq)]
pub struct DailyPrice {
    /// Same convention as `models::CollectionCard::finish`.
    pub finish: String,
    /// In the retailer's currency.
    pub price: f64,
    /// UTC day the price is as of.
    pub recorded_on: chrono::NaiveDate,
}

/// One retailer's current price for one finish of a card, to be recorded
/// in price history.
#[derive(Debug, Clone, PartialEq)]
pub struct PricePoint {
    pub card_uuid: CardID,
    pub retailer: String,
    /// Same convention as `models::CollectionCard::finish`: `""` is the
    /// default finish, anything else is game-specific.
    pub finish: String,
    pub price: f64,
    /// ISO 4217 code `price` is in.
    pub currency: String,
    /// UTC day the price is as of.
    pub recorded_on: chrono::NaiveDate,
}

/// One retailer's price for one finish of a card on a given day.
#[derive(Debug, Clone, PartialEq, serde::Serialize, schemars::JsonSchema)]
pub struct PriceHistoryEntry {
    pub retailer: String,
    /// Same convention as `models::CollectionCard::finish`: `""` is the
    /// default finish, anything else is game-specific.
    pub finish: String,
    pub price: f64,
    /// ISO 4217 code `price` is in.
    pub currency: String,
    /// UTC day the price is as of.
    pub recorded_on: chrono::NaiveDate,
}

/// A single shareable, read-only link granting public access to a collection.
#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
pub struct ShareLink {
    pub token: String,
    pub collection_id: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum UpdateEntryResult {
    Updated,
    NotFound,
    ValidationError(String),
}

/// Why a board rename did or didn't happen.
///
/// Renaming onto a name the deck already uses is refused rather than merged: folding one board's
/// cards into another's silently is not what the user asked for, and it can't be undone.
#[derive(Debug, Clone, PartialEq)]
pub enum BoardRenameResult {
    Renamed,
    NoSuchBoard,
    NameTaken,
    InvalidName,
}

#[derive(Debug, Clone)]
pub struct PurchaseSummary {
    /// ISO 4217 code `total_paid` is in.
    pub currency: String,
    pub total_paid: f64,
    pub quantity: i32,
}

#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
pub struct PurchaseHistoryEntry {
    pub id: i64,
    pub card_uuid: String,
    pub finish: String,
    pub quantity: i32,
    pub price_per_unit: Option<f64>,
    /// ISO 4217 code `price_per_unit` is in.
    pub currency: String,
    pub provider: String,
    pub recorded_at: String,
}

/// Scoped read access to one deck, from [`PersistenceSystem::deck`].
pub struct Deck<'a> {
    storage: &'a SQLitePersistenceSystem,
    name: CollectionID,
}

/// Scoped write access to one deck, from [`PersistenceSystem::deck_mut`].
pub struct DeckMut<'a> {
    storage: &'a mut SQLitePersistenceSystem,
    name: CollectionID,
}

impl PersistenceSystem {
    pub fn deck(&self, name: impl Into<CollectionID>) -> Deck<'_> {
        match self {
            Self::SQLitePersistenceSystem(storage) => storage.deck(name),
        }
    }

    pub fn deck_mut(&mut self, name: impl Into<CollectionID>) -> DeckMut<'_> {
        match self {
            Self::SQLitePersistenceSystem(storage) => storage.deck_mut(name),
        }
    }
}

impl SQLitePersistenceSystem {
    pub fn deck(&self, name: impl Into<CollectionID>) -> Deck<'_> {
        Deck {
            storage: self,
            name: name.into(),
        }
    }

    pub fn deck_mut(&mut self, name: impl Into<CollectionID>) -> DeckMut<'_> {
        DeckMut {
            storage: self,
            name: name.into(),
        }
    }
}

impl Deck<'_> {
    /// Every card in the deck, across all boards.
    ///
    /// Decks are bounded lists, so this is deliberately unpaginated.
    pub async fn cards(&self) -> eyre::Result<Vec<DeckCard>> {
        self.storage.deck_cards(&self.name).await
    }

    /// Slots in the deck, across all boards and finishes.
    ///
    /// A card counts the greater of its owned and wanted copies, not their sum.
    pub async fn card_count(&self) -> eyre::Result<i64> {
        self.storage.deck_card_count(&self.name).await
    }

    /// The deck's boards, in display order.
    pub async fn boards(&self) -> eyre::Result<Vec<DeckBoard>> {
        self.storage.deck_boards(&self.name).await
    }

    /// Build state and physical location.
    ///
    /// A deck with no stored row is simply not built.
    pub async fn meta(&self) -> eyre::Result<DeckMeta> {
        self.storage.deck_meta(&self.name).await
    }
}

impl DeckMut<'_> {
    /// Every card in the deck; see [`Deck::cards`].
    pub async fn cards(&self) -> eyre::Result<Vec<DeckCard>> {
        self.storage.deck_cards(&self.name).await
    }

    /// The deck's boards; see [`Deck::boards`].
    pub async fn boards(&self) -> eyre::Result<Vec<DeckBoard>> {
        self.storage.deck_boards(&self.name).await
    }

    /// Changes one card's owned and wanted counts on one board.
    ///
    /// Additive with respect to ownership: never touches `cards`, so putting a card in a deck
    /// doesn't deduct it from any collection. Use [`DeckMut::take_card_from`] when the copies
    /// should actually leave the collection. Returns `None` if the row emptied and was removed.
    ///
    /// Declares the board if the deck hasn't got one, board names being free-form.
    #[allow(clippy::too_many_arguments)]
    pub async fn adjust_card(
        &mut self,
        card_uuid: &CardID,
        finish: &str,
        board: &str,
        quantity: i32,
        want_quantity: i32,
        time_added: &str,
        provider: &str,
    ) -> eyre::Result<Option<DeckCard>> {
        self.storage
            .adjust_deck_card(
                &self.name,
                card_uuid,
                finish,
                board,
                quantity,
                want_quantity,
                time_added,
                provider,
            )
            .await
    }

    /// Moves copies of a card between two of the deck's boards, in one transaction so they can't
    /// be duplicated or lost midway.
    ///
    /// Moving more than the source board holds moves what's there. Owned and wanted copies move
    /// independently.
    pub async fn move_card(
        &mut self,
        card_uuid: &CardID,
        finish: &str,
        from_board: &str,
        to_board: &str,
        quantity: u32,
        want_quantity: u32,
    ) -> eyre::Result<()> {
        self.storage
            .move_deck_card(
                &self.name,
                card_uuid,
                finish,
                from_board,
                to_board,
                quantity,
                want_quantity,
            )
            .await
    }

    /// Adds a board unless the deck already has one by that name, placing it last.
    pub async fn add_board(&mut self, board: &str) -> eyre::Result<Vec<DeckBoard>> {
        self.storage.add_deck_board(&self.name, board).await
    }

    /// Renames one of the deck's boards, taking its cards with it.
    pub async fn rename_board(&mut self, from: &str, to: &str) -> eyre::Result<BoardRenameResult> {
        self.storage.rename_deck_board(&self.name, from, to).await
    }

    /// Removes a board and every card on it. `false` if the deck had no such board.
    pub async fn delete_board(&mut self, board: &str) -> eyre::Result<bool> {
        self.storage.delete_deck_board(&self.name, board).await
    }

    /// Reorders the deck's boards. Boards left out of the list keep their place after the ones in
    /// it, so a partial order can't drop one.
    pub async fn reorder_boards(&mut self, boards: &[String]) -> eyre::Result<Vec<DeckBoard>> {
        self.storage.reorder_deck_boards(&self.name, boards).await
    }

    /// Moves copies of a card out of a collection and onto one of the deck's boards.
    ///
    /// A transfer rather than an allocation: the copies leave the collection. Returns how many
    /// moved, which is capped at what the collection holds.
    pub async fn take_card_from(
        &mut self,
        collection: &CollectionID,
        card_uuid: &CardID,
        finish: &str,
        board: &str,
        quantity: u32,
    ) -> eyre::Result<i32> {
        self.storage
            .move_card_into_deck(collection, &self.name, card_uuid, finish, board, quantity)
            .await
    }

    /// Moves copies of a card off one of the deck's boards and into a collection.
    ///
    /// The reverse of [`DeckMut::take_card_from`]. Only copies the deck holds move: a wanted slot
    /// is not a card.
    pub async fn give_card_to(
        &mut self,
        collection: &CollectionID,
        card_uuid: &CardID,
        finish: &str,
        board: &str,
        quantity: u32,
    ) -> eyre::Result<i32> {
        self.storage
            .move_card_out_of_deck(&self.name, collection, card_uuid, finish, board, quantity)
            .await
    }

    pub async fn set_meta(
        &mut self,
        built: bool,
        location: Option<&str>,
        notes: Option<&str>,
    ) -> eyre::Result<DeckMeta> {
        self.storage
            .set_deck_meta(&self.name, built, location, notes)
            .await
    }
}
