//! Price sources: where a retrieval system's card prices come from.
//!
//! A retrieval system holds any number of price sources (see
//! `RetrievalSystemTrait::price_sources`) and merges what they return. Each
//! source can list a card under several retailers (MTGJSON has Cardmarket,
//! TCGplayer, Card Kingdom…), keyed in `CardPrices::paper`; every retailer
//! key is something a user can rank in `price_source_priority`.

use std::{collections::HashMap, sync::Arc};

use enum_dispatch::enum_dispatch;
use models::CardPrices;
use rusqlite::Connection;
use tokio::sync::Mutex;

use crate::systems::sql_helpers::sql_placeholders;
use crate::systems::sqlite::prices as mtgjson;
use crate::systems::tcgcsv::{self, Game, PricesDb};

/// A retailer a price source may list cards under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetailerInfo {
    /// Key the retailer's prices are listed under in `CardPrices::paper`.
    pub key: String,
    /// Id of the price source listing it (`PriceSourceTrait::id`).
    pub source: String,
}

#[enum_dispatch(PriceSource)]
#[allow(async_fn_in_trait)]
pub trait PriceSourceTrait {
    /// Stable id of the source, e.g. `mtgjson`.
    fn id(&self) -> &str;

    /// Keys (in `CardPrices::paper`) of every retailer this source can list.
    fn retailers(&self) -> Vec<String>;

    /// Current prices of each of `ids` the source has any for, keyed by card
    /// id. Only the source's own retailers are in each `CardPrices::paper`.
    async fn get_bulk_card_prices(&self, ids: &[String]) -> eyre::Result<HashMap<String, CardPrices>>;

    /// Fetches the source's latest prices. `false` when there's nothing to
    /// update (no database configured, or prices that never change).
    async fn update(&self) -> eyre::Result<bool> {
        Ok(false)
    }

    /// Forgets anything read so far, so the next lookup sees the prices that
    /// are on disk now.
    async fn reset(&self) {}
}

#[enum_dispatch]
#[derive(Debug, Clone)]
pub enum PriceSource {
    MtgJsonPriceSource,
    TcgCsvPriceSource,
}

/// Merges `incoming` into `into`, card by card. A retailer already present
/// is kept: earlier sources win a clash.
pub(crate) fn merge_prices(into: &mut HashMap<String, CardPrices>, incoming: HashMap<String, CardPrices>) {
    for (id, prices) in incoming {
        match into.get_mut(&id) {
            None => {
                into.insert(id, prices);
            }
            Some(existing) => {
                for (retailer, rp) in prices.paper {
                    existing.paper.entry(retailer).or_insert(rp);
                }
            }
        }
    }
}

// --- MTGJSON ---

/// MTGJSON's `AllPricesToday` paper retail prices, for Magic.
#[derive(Debug, Clone)]
pub struct MtgJsonPriceSource {
    path: Option<String>,
    /// Opened on first lookup and dropped by `reset` so the next lookup sees
    /// a freshly downloaded file (see `mtgjson::open_prices`).
    conn: Arc<Mutex<Option<Connection>>>,
}

impl MtgJsonPriceSource {
    pub const ID: &'static str = "mtgjson";
    /// The paper retailers MTGJSON lists.
    pub const RETAILERS: &'static [&'static str] = &["cardkingdom", "cardmarket", "cardsphere", "manapool", "tcgplayer"];

    pub fn new(path: Option<String>) -> Self {
        Self {
            path,
            conn: Arc::new(Mutex::new(None)),
        }
    }
}

impl PriceSourceTrait for MtgJsonPriceSource {
    fn id(&self) -> &str {
        Self::ID
    }

    fn retailers(&self) -> Vec<String> {
        Self::RETAILERS.iter().map(|r| r.to_string()).collect()
    }

    async fn get_bulk_card_prices(&self, ids: &[String]) -> eyre::Result<HashMap<String, CardPrices>> {
        let Some(path) = &self.path else {
            return Ok(HashMap::new());
        };
        if ids.is_empty() || !std::path::Path::new(path).exists() {
            return Ok(HashMap::new());
        }
        let mut conn = self.conn.lock().await;
        if conn.is_none() {
            *conn = Some(mtgjson::open_prices(path)?);
        }
        mtgjson::query_prices(conn.as_ref().expect("opened above"), ids)
    }

    async fn update(&self) -> eyre::Result<bool> {
        let Some(path) = &self.path else {
            return Ok(false);
        };
        crate::systems::sqlite::download_prices(path).await?;
        self.reset().await;
        Ok(true)
    }

    async fn reset(&self) {
        *self.conn.lock().await = None;
    }
}

// --- TCGCSV ---

/// TCGplayer's prices from a TCGCSV snapshot (see `systems::tcgcsv`).
#[derive(Debug, Clone)]
pub struct TcgCsvPriceSource {
    game: &'static Game,
    /// Name of the snapshot on mirrors.
    mirror_stem: &'static str,
    db: PricesDb,
    /// The game's cards db, when it stores each card's TCGplayer product id
    /// (`cards.idTCGP`). Otherwise the snapshot's `card_products` table
    /// matches cards to products.
    cards: Option<Arc<Mutex<Connection>>>,
}

impl TcgCsvPriceSource {
    pub const ID: &'static str = "tcgcsv";

    pub(crate) fn new(
        game: &'static Game,
        mirror_stem: &'static str,
        db: PricesDb,
        cards: Option<Arc<Mutex<Connection>>>,
    ) -> Self {
        Self { game, mirror_stem, db, cards }
    }

    /// The `(card id, product id)` of each of `ids` with a known product.
    async fn products(&self, ids: &[String]) -> eyre::Result<Option<Vec<(String, i64)>>> {
        let Some(cards) = &self.cards else {
            return self.db.with(|conn| tcgcsv::products_for_cards(conn, ids)).await;
        };
        let conn = cards.lock().await;
        let mut stmt = conn.prepare(&format!(
            "SELECT cardId, idTCGP FROM cards WHERE idTCGP > 0 AND cardId IN ({})",
            sql_placeholders(ids.len())
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(ids.iter()), |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(Some(rows.collect::<Result<_, _>>()?))
    }
}

impl PriceSourceTrait for TcgCsvPriceSource {
    fn id(&self) -> &str {
        Self::ID
    }

    fn retailers(&self) -> Vec<String> {
        vec![tcgcsv::RETAILER.to_string()]
    }

    async fn get_bulk_card_prices(&self, ids: &[String]) -> eyre::Result<HashMap<String, CardPrices>> {
        if ids.is_empty() || self.db.path().is_none() {
            return Ok(HashMap::new());
        }
        let products = match self.products(ids).await? {
            Some(p) if !p.is_empty() => p,
            _ => return Ok(HashMap::new()),
        };
        let printings = self.game.printings;
        Ok(self
            .db
            .with(|conn| tcgcsv::card_prices(conn, products, &printings))
            .await?
            .unwrap_or_default())
    }

    async fn update(&self) -> eyre::Result<bool> {
        let Some(path) = self.db.path() else {
            return Ok(false);
        };
        tcgcsv::download_prices_db(self.game, self.mirror_stem, path).await?;
        self.db.reset().await;
        Ok(true)
    }

    async fn reset(&self) {
        self.db.reset().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prices(id: &str, retailers: &[(&str, f64)]) -> CardPrices {
        CardPrices {
            uuid: id.to_string(),
            paper: retailers
                .iter()
                .map(|(r, p)| {
                    (
                        r.to_string(),
                        models::RetailerPrices { normal: Some(*p), foil: None, currency: "USD".to_string(), date: None },
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn merge_keeps_every_retailer_and_the_first_of_a_clash() {
        let mut merged = HashMap::from([("a".to_string(), prices("a", &[("tcgplayer", 1.0)]))]);
        merge_prices(
            &mut merged,
            HashMap::from([
                ("a".to_string(), prices("a", &[("tcgplayer", 9.0), ("cardmarket", 2.0)])),
                ("b".to_string(), prices("b", &[("cardmarket", 3.0)])),
            ]),
        );
        assert_eq!(merged["a"].paper["tcgplayer"].normal, Some(1.0));
        assert_eq!(merged["a"].paper["cardmarket"].normal, Some(2.0));
        assert_eq!(merged["b"].paper["cardmarket"].normal, Some(3.0));
    }

    #[tokio::test]
    async fn a_system_serves_prices_through_its_sources() {
        use crate::{RetrievalSystemTrait, systems::sqlite::MagicSQLiteRetrievalSystem};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prices.sqlite");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE prices (uuid TEXT, date TEXT, source TEXT, provider TEXT, priceType TEXT, finish TEXT, price REAL, currency TEXT);
             INSERT INTO prices VALUES ('card', '2026-05-22', 'paper', 'cardmarket', 'retail', 'normal', 3.5, 'EUR');
             INSERT INTO prices VALUES ('card', '2026-05-22', 'paper', 'tcgplayer', 'retail', 'normal', 4.0, 'USD');",
        )
        .unwrap();
        drop(conn);

        let system = MagicSQLiteRetrievalSystem::new(None, Some(path.to_string_lossy().into_owned())).unwrap();
        let ids: Vec<&str> = system.price_sources().iter().map(|s| s.id()).collect();
        assert_eq!(ids, ["mtgjson"]);
        assert!(system.retailers().iter().any(|r| r.key == "cardmarket" && r.source == "mtgjson"));

        let got = system.get_card_prices("card").await.unwrap().unwrap();
        assert_eq!(got.paper["cardmarket"].normal, Some(3.5));
        assert_eq!(got.paper["tcgplayer"].normal, Some(4.0));
        assert!(system.get_card_prices("other").await.unwrap().is_none());
    }
}
