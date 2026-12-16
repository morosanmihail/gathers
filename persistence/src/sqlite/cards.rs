use crate::{CollectionCard, CollectionCardsParams, CollectionSortField};
use models::CollectionID;
use models::filters::SortOrder;
use rusqlite::{Connection, OptionalExtension};

pub(super) fn add_cards(
    conn: &Connection,
    collection_id: &CollectionID,
    cards: &[CollectionCard],
) -> eyre::Result<Vec<CollectionCard>> {
    if cards.is_empty() {
        return Ok(vec![]);
    }

    // Rows with no existing (uuid, finish) in this collection get their
    // initial quantity/want_quantity floored at 0 in Rust before the INSERT —
    // otherwise removing (or un-wanting) a (uuid, finish) that was never
    // added would insert a negative-quantity "ghost" row instead of being a
    // no-op: the ON CONFLICT clamp below only clamps `existing + delta`, and
    // there's no existing row here for it to clamp against. (Sums are also
    // capped at i32::MAX, the most a row can be read back as.) This can't be
    // done in the VALUES clause itself (e.g. `MAX(?, 0)`) because that
    // expression also becomes `EXCLUDED.quantity`, which the ON CONFLICT
    // branch needs un-clamped to correctly compute `existing + delta`.
    let existing: std::collections::HashSet<(String, String)> = {
        let mut stmt = conn.prepare("SELECT uuid, finish FROM cards WHERE collection = ?1")?;
        stmt.query_map(rusqlite::params![collection_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .flatten()
        .collect()
    };

    let placeholders = cards
        .iter()
        .map(|_| "(?, ?, ?, ?, ?, ?, ?, ?)")
        .collect::<Vec<_>>()
        .join(",");
    let mut query_params: Vec<String> = vec![];
    for c in cards {
        let is_new = !existing.contains(&(c.uuid.clone(), c.finish.clone()));
        let quantity = if is_new { c.quantity.max(0) } else { c.quantity };
        let want_quantity = if is_new { c.want_quantity.max(0) } else { c.want_quantity };
        query_params.push(c.uuid.clone());
        query_params.push(c.finish.clone());
        query_params.push(collection_id.clone());
        query_params.push(quantity.to_string());
        query_params.push(want_quantity.to_string());
        query_params.push(c.time_added.clone());
        query_params.push(c.time_added.clone()); // timeupdated = timeadded on creation
        query_params.push(c.provider.clone());
    }
    let query = format!(
        "INSERT INTO cards (uuid, finish, collection, quantity, want_quantity, timeadded, timeupdated, provider)
VALUES {}
ON CONFLICT (uuid, finish, collection) DO UPDATE SET
 quantity = max(min(cards.quantity + EXCLUDED.quantity, 2147483647), 0),
 want_quantity = max(min(cards.want_quantity + EXCLUDED.want_quantity, 2147483647), 0),
 timeupdated = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
RETURNING uuid, finish, collection, quantity, want_quantity, timeadded, provider",
        placeholders
    );
    let mut stmt = conn.prepare(&query)?;
    let result: Vec<CollectionCard> = stmt
        .query_map(rusqlite::params_from_iter(query_params.iter()), |row| {
            Ok(CollectionCard {
                uuid: row.get(0)?,
                finish: row.get(1)?,
                collection: row.get(2)?,
                quantity: row.get(3)?,
                want_quantity: row.get(4)?,
                time_added: row.get(5)?,
                provider: row.get(6)?,
            })
        })?
        .collect::<Result<_, _>>()?;

    conn.execute("DELETE FROM cards WHERE quantity = 0 AND want_quantity = 0", [])?;

    Ok(result)
}

/// Distinct uuids of every row under `provider`, across all collections and decks.
pub(super) fn tracked_uuids(conn: &Connection, provider: &str) -> eyre::Result<Vec<String>> {
    // UNION, not UNION ALL: a card in both a collection and a deck is one card to price
    let mut stmt = conn.prepare(
        "SELECT uuid FROM cards WHERE provider = ?1
         UNION
         SELECT uuid FROM deck_cards WHERE provider = ?1
         ORDER BY uuid",
    )?;
    let uuids = stmt
        .query_map(rusqlite::params![provider], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(uuids)
}

/// The `(quantity, want_quantity, provider)` of one card+finish row, if the
/// collection has it.
pub(super) fn get_row(
    conn: &Connection,
    collection_id: &CollectionID,
    uuid: &str,
    finish: &str,
) -> eyre::Result<Option<(i32, i32, String)>> {
    Ok(conn
        .query_row(
            "SELECT quantity, want_quantity, provider FROM cards WHERE collection = ?1 AND uuid = ?2 AND finish = ?3",
            rusqlite::params![collection_id, uuid, finish],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?)
}

/// SQL condition (and its bound params) hiding rows whose provider is a
/// plugin that isn't in `enabled`; see
/// `CollectionCardsParams::enabled_plugin_providers`. Compared
/// case-insensitively, since rows stored before providers were lowercased
/// can still carry the plugin's configured casing. `first_param` is the
/// index of the first `?N` placeholder this may use.
pub(super) fn plugin_scope_condition(
    enabled: Option<&[String]>,
    first_param: usize,
) -> Option<(String, Vec<String>)> {
    const IS_PLUGIN: &str = "substr(lower(provider), 1, 7) = 'plugin-'";
    let enabled = enabled?;
    if enabled.is_empty() {
        return Some((format!("NOT ({IS_PLUGIN})"), vec![]));
    }
    let placeholders: Vec<String> = (0..enabled.len())
        .map(|j| format!("?{}", first_param + j))
        .collect();
    Some((
        format!(
            "(NOT ({IS_PLUGIN}) OR lower(provider) IN ({}))",
            placeholders.join(", ")
        ),
        enabled.iter().map(|p| p.to_lowercase()).collect(),
    ))
}

pub(super) fn get_paginated(
    conn: &Connection,
    collection_id: &CollectionID,
    params: CollectionCardsParams,
) -> eyre::Result<Vec<CollectionCard>> {
    let mut conditions = vec!["collection = ?1".to_string()];
    let mut query_params: Vec<String> = vec![collection_id.clone()];
    let mut i = 2usize;

    if let Some(provider) = &params.provider {
        conditions.push(format!("provider = ?{i}"));
        query_params.push(provider.clone());
        i += 1;
    } else if !params.providers.is_empty() {
        let placeholders: Vec<String> = params
            .providers
            .iter()
            .enumerate()
            .map(|(j, _)| format!("?{}", i + j))
            .collect();
        conditions.push(format!("provider IN ({})", placeholders.join(", ")));
        query_params.extend(params.providers.clone());
        i += params.providers.len();
    }

    if let Some((condition, scope_params)) =
        plugin_scope_condition(params.enabled_plugin_providers.as_deref(), i)
    {
        conditions.push(condition);
        i += scope_params.len();
        query_params.extend(scope_params);
    }

    // Sorts (and paginates) over individual (uuid, finish) rows, not
    // distinct cards — a card with several finishes contributes one row
    // per finish. Grouping those back into "one card, several finishes"
    // is a display-layer concern (see `models::CollectionCard::finish`).
    let sort_col = match &params.sort_by {
        Some(CollectionSortField::Quantity) => "quantity",
        Some(CollectionSortField::WantQuantity) => "want_quantity",
        Some(CollectionSortField::Provider) => "provider",
        _ => "timeadded",
    };
    let sort_dir = if matches!(&params.sort_order, Some(SortOrder::Desc)) {
        "DESC"
    } else {
        "ASC"
    };

    let query = format!(
        "SELECT uuid, finish, quantity, want_quantity, timeadded, provider \
         FROM cards WHERE {} ORDER BY {} {} LIMIT ?{} OFFSET ?{}",
        conditions.join(" AND "),
        sort_col,
        sort_dir,
        i,
        i + 1,
    );
    // SQLite integers are i64; anything larger is a type error, not "all".
    query_params.push(params.limit.min(i64::MAX as usize).to_string());
    query_params.push(params.offset.min(i64::MAX as usize).to_string());

    let collection_id = collection_id.clone();
    let mut stmt = conn.prepare(&query)?;
    let cards: Vec<CollectionCard> = stmt
        .query_map(rusqlite::params_from_iter(query_params.iter()), |row| {
            Ok(CollectionCard {
                uuid: row.get(0)?,
                finish: row.get(1)?,
                quantity: row.get(2)?,
                want_quantity: row.get(3)?,
                time_added: row.get(4)?,
                collection: collection_id.clone(),
                provider: row.get(5)?,
            })
        })?
        .collect::<Result<_, _>>()?;

    Ok(cards)
}
