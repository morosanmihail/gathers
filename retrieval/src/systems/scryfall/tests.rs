use super::parsing::parse_card;
use super::*;
use models::CardColour;

/// Real Scryfall API responses (captured verbatim), used to test parsing
/// without hitting the network.
const BIRGI_MODAL_DFC: &str = include_str!("testdata/birgi_dfc.json");
const LIGHTNING_BOLT: &str = include_str!("testdata/lightning_bolt.json");
const SEARCH_BIRGI: &str = include_str!("testdata/search_birgi.json");
const SPLIT_FIRE_ICE: &str = include_str!("testdata/split_fire_ice.json");
const ADVENTURE_BONECRUSHER: &str = include_str!("testdata/adventure_bonecrusher.json");
const TRANSFORM_DELVER: &str = include_str!("testdata/transform_delver.json");
const SETS_RESPONSE: &str = include_str!("testdata/sets_response.json");
const COLLECTION_RESPONSE: &str = include_str!("testdata/collection_response.json");
const TOKEN_GOBLIN: &str = include_str!("testdata/token_goblin.json");

fn parse_fixture(json: &str) -> Card {
    let value: Value = serde_json::from_str(json).expect("fixture should be valid JSON");
    parse_card(value.as_object().expect("fixture should be a JSON object"))
        .expect("fixture should parse into a Card")
}

fn as_magic(card: Card) -> models::MagicCard {
    match card {
        Card::Magic(c) => c,
        other => panic!("expected a Magic card, got {other:?}"),
    }
}

#[test]
fn parses_normal_single_faced_card() {
    let card = as_magic(parse_fixture(LIGHTNING_BOLT));
    assert_eq!(card.name, "Lightning Bolt");
    assert_eq!(card.text, "Lightning Bolt deals 3 damage to any target.");
    assert_eq!(card.mana_cost, "{R}");
}

/// Regression test for the reported bug: Scryfall moves face-specific fields
/// (oracle_text, mana_cost, power, toughness, colors) off the top-level card
/// object and into `card_faces` for modal DFCs, so a card like Birgi must not
/// be dropped by `parse_card` for lacking a top-level `oracle_text`.
#[test]
fn parses_modal_double_faced_card() {
    let card = as_magic(parse_fixture(BIRGI_MODAL_DFC));

    assert_eq!(
        card.name,
        "Birgi, God of Storytelling // Harnfel, Horn of Bounty"
    );
    assert_eq!(
        card.type_line,
        "Legendary Creature — God // Legendary Artifact"
    );

    // Combines both faces' oracle text rather than being empty/missing.
    assert!(card.text.contains("Whenever you cast a spell, add"));
    assert!(
        card.text
            .contains("Exile the top two cards of your library")
    );

    // Falls back to the front face for fields Scryfall omits at the top
    // level for multi-faced cards.
    assert_eq!(card.mana_cost, "{2}{R}");
    assert_eq!(card.power, Some("3".to_string()));
    assert_eq!(card.toughness, Some("3".to_string()));
    assert_eq!(card.colors, vec![CardColour::Red]);
}

#[test]
fn search_results_include_double_faced_cards() {
    let value: Value = serde_json::from_str(SEARCH_BIRGI).expect("valid JSON");
    let cards_array = value
        .get("data")
        .and_then(Value::as_array)
        .expect("data array");

    let cards: Vec<Card> = cards_array
        .iter()
        .filter_map(|c| c.as_object().and_then(parse_card))
        .collect();

    assert!(
        !cards.is_empty(),
        "the modal DFC in the search results should not be dropped"
    );
}

/// Regression test: this fixture was captured with `unique=prints`, so every
/// distinct printing (khm, prm, pkhm, ...) of Birgi comes back as its own
/// entry with its own id, rather than being collapsed to one art per name.
#[test]
fn search_results_keep_every_printing_as_a_separate_card() {
    let value: Value = serde_json::from_str(SEARCH_BIRGI).expect("valid JSON");
    let cards_array = value
        .get("data")
        .and_then(Value::as_array)
        .expect("data array");

    let cards: Vec<models::MagicCard> = cards_array
        .iter()
        .filter_map(|c| c.as_object().and_then(parse_card))
        .map(as_magic)
        .collect();

    assert!(
        cards.len() > 1,
        "expected multiple printings, got {}",
        cards.len()
    );
    let ids: std::collections::HashSet<_> = cards.iter().map(|c| c.id.clone()).collect();
    assert_eq!(
        ids.len(),
        cards.len(),
        "each printing should have a distinct id"
    );
    assert!(cards.iter().any(|c| c.set_code == "khm"));
    assert!(cards.iter().any(|c| c.set_code == "prm"));
}

#[test]
fn parses_split_card() {
    let card = as_magic(parse_fixture(SPLIT_FIRE_ICE));
    assert_eq!(card.name, "Fire // Ice");
    // Split cards keep combined mana_cost/colors at the top level already.
    assert_eq!(card.mana_cost, "{1}{R} // {1}{U}");
    assert!(card.text.contains("Fire deals 2 damage"));
    assert!(card.text.contains("Tap target permanent"));
}

#[test]
fn parses_adventure_card() {
    let card = as_magic(parse_fixture(ADVENTURE_BONECRUSHER));
    assert_eq!(card.name, "Bonecrusher Giant // Stomp");
    assert_eq!(card.power, Some("4".to_string()));
    assert_eq!(card.toughness, Some("3".to_string()));
    assert!(card.text.contains("becomes the target of a spell"));
    assert!(card.text.contains("Stomp deals 2 damage to any target"));
}

#[test]
fn parses_transform_card_front_face_stats() {
    let card = as_magic(parse_fixture(TRANSFORM_DELVER));
    assert_eq!(card.name, "Delver of Secrets // Insectile Aberration");
    // Front face (Delver of Secrets) stats used as the fallback.
    assert_eq!(card.power, Some("1".to_string()));
    assert_eq!(card.toughness, Some("1".to_string()));
    assert_eq!(card.mana_cost, "{U}");
    assert_eq!(card.colors, vec![CardColour::Blue]);
}

#[test]
fn parses_sets_response() {
    let json: Value = serde_json::from_str(SETS_RESPONSE).expect("valid JSON");
    let sets = parsing::parse_sets_response(&json);

    assert_eq!(sets.len(), 4);
    assert!(sets.iter().any(|s| s.code == "khm" && s.name == "Kaldheim"));
    assert!(
        sets.iter()
            .any(|s| s.code == "lea" && s.name == "Limited Edition Alpha")
    );
}

#[test]
fn parses_collection_response_skips_not_found() {
    let json: Value = serde_json::from_str(COLLECTION_RESPONSE).expect("valid JSON");
    let resolved = parsing::parse_collection_response(&json);

    assert_eq!(resolved.len(), 2);
    assert!(resolved.contains(&(
        "khm".to_string(),
        "123".to_string(),
        "44657ab1-0a6a-4a5f-9688-86f239083821".to_string()
    )));
    assert!(resolved.contains(&(
        "lea".to_string(),
        "1".to_string(),
        "d5c83259-9b90-47c2-b48e-c7d78519e792".to_string()
    )));
    // "zzzz"/"999" was in `not_found` and must not appear.
    assert!(!resolved.iter().any(|(set, _, _)| set == "zzzz"));
}

#[test]
fn parses_vanilla_token() {
    let card = as_magic(parse_fixture(TOKEN_GOBLIN));
    assert_eq!(card.name, "Goblin");
    assert_eq!(card.set_code, "tm13");
    assert_eq!(card.collector_number, "6");
    assert_eq!(card.text, "");
    assert_eq!(card.types, vec!["Token", "Creature"]);
    assert_eq!(card.subtypes, vec!["Goblin"]);
}

#[test]
fn parses_collection_not_found() {
    let json: Value = serde_json::from_str(COLLECTION_RESPONSE).expect("valid JSON");
    assert_eq!(
        parsing::parse_not_found(&json),
        vec![("zzzz".to_string(), "999".to_string())]
    );
}

#[test]
fn not_found_is_only_the_not_found_error() {
    let not_found = serde_json::json!({ "object": "error", "code": "not_found", "details": "x" });
    let bad_request = serde_json::json!({ "object": "error", "code": "bad_request", "details": "x" });
    assert!(is_not_found(&not_found));
    assert!(!is_not_found(&bad_request));
    assert!(!is_not_found(&serde_json::json!({ "object": "list", "data": [] })));
}

/// Scryfall leaves tokens out of a search unless asked for; every search asks.
#[tokio::test]
#[ignore]
async fn search_finds_tokens() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem {};
    let cards = r
        .search_cards(CardSearchFilters::new().with_name("Eldrazi Spawn"), None, None)
        .await?;
    assert!(!cards.is_empty());
    assert!(cards.iter().all(|c| as_magic(c.clone()).types.contains(&"Token".to_string())));
    Ok(())
}

/// Tokens come back alongside cards of the same name.
#[tokio::test]
#[ignore]
async fn search_finds_cards_and_tokens_together() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem {};
    let cards = r
        .search_cards(CardSearchFilters::new().with_name("Goblin"), None, None)
        .await?;
    let cards: Vec<_> = cards.into_iter().map(as_magic).collect();
    let is_token = |c: &models::MagicCard| c.types.contains(&"Token".to_string());
    assert!(cards.iter().any(is_token), "tokens named Goblin are found");
    assert!(cards.iter().any(|c| !is_token(c)), "cards named Goblin are found");
    Ok(())
}

/// Selecting several card types finds cards of any of them.
#[tokio::test]
#[ignore]
async fn search_any_types_matches_either_type() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem {};
    let cards = r
        .search_cards(
            CardSearchFilters::new()
                .with_set_code("m13")
                .with_any_types(vec!["Artifact".to_string(), "Enchantment".to_string()]),
            None,
            None,
        )
        .await?;
    let cards: Vec<_> = cards.into_iter().map(as_magic).collect();
    let has = |t: &str| cards.iter().any(|c| c.types.contains(&t.to_string()));
    assert!(has("Artifact") && has("Enchantment"));
    assert!(cards
        .iter()
        .all(|c| c.types.contains(&"Artifact".to_string()) || c.types.contains(&"Enchantment".to_string())));
    Ok(())
}

/// Scryfall's type catalog, with tokens added.
#[tokio::test]
#[ignore]
async fn card_types_include_tokens() -> eyre::Result<()> {
    let types = ScryfallRetrievalSystem {}.get_card_types().await?;
    for t in ["Artifact", "Creature", "Enchantment", "Token"] {
        assert!(types.contains(&t.to_string()), "{t} missing from {types:?}");
    }
    let mut sorted = types.clone();
    sorted.sort();
    assert_eq!(types, sorted);
    Ok(())
}

/// Set codes come back in the caller's spelling, tokens included.
#[tokio::test]
#[ignore]
async fn bulk_search_resolves_tokens_in_the_callers_set_spelling() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem {};
    let mut resolved = r
        .bulk_search_cards(vec![
            ("M13".to_string(), "39".to_string()),
            ("TM13".to_string(), "6".to_string()),
            ("TM13".to_string(), "999".to_string()),
        ])
        .await?;
    resolved.sort();
    assert_eq!(
        resolved,
        vec![
            ("M13".to_string(), "39".to_string(), "d28eb320-aea7-466e-8718-de8652a2b191".to_string()),
            ("TM13".to_string(), "6".to_string(), "0e67efea-8a80-42ec-8e77-07d387d933d4".to_string()),
        ]
    );
    Ok(())
}

#[tokio::test]
#[ignore]
async fn get_basic_card() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem {};
    let card = r
        .search_cards(
            CardSearchFilters {
                name: Some("Panharmonicon".to_string()),
                ..Default::default()
            },
            None,
            None,
        )
        .await?;

    // Every printing/art comes back as its own entry (unique=prints), not
    // collapsed to a single art per name.
    assert!(!card.is_empty(), "expected at least one printing");
    let card = card.first().expect("No card?");
    let card = if let Card::Magic(card) = card {
        card
    } else {
        panic!("Not a Magic card")
    };
    assert_eq!(card.name, "Panharmonicon");
    assert_eq!(card.color_identity, vec![]);

    Ok(())
}

#[tokio::test]
#[ignore]
async fn get_cards_by_ids() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem {};
    let test_ids = vec![
        "998d0cc8-ca2a-41c3-ab65-d05c26ab8278".to_string(),
        "9a6cd6f6-ae6e-4a77-95ca-64c6882357d5".to_string(),
        "70dd138f-391a-4956-bc2a-fe186429c71a".to_string(),
    ];

    let result = r.get_cards_by_ids(test_ids).await?;

    assert_eq!(result.len(), 3);
    assert!(result.contains_key("998d0cc8-ca2a-41c3-ab65-d05c26ab8278"));
    assert!(result.contains_key("9a6cd6f6-ae6e-4a77-95ca-64c6882357d5"));
    assert!(result.contains_key("70dd138f-391a-4956-bc2a-fe186429c71a"));

    Ok(())
}

#[tokio::test]
#[ignore]
async fn test_search_by_types() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem::new()?;

    let creatures = r
        .search_cards(
            CardSearchFilters {
                types: Some(vec!["Creature".to_string()]),
                ..Default::default()
            },
            None,
            Some(5),
        )
        .await?;

    assert!(!creatures.is_empty(), "Should find at least one creature");

    for card in creatures {
        let card = if let Card::Magic(card) = card {
            card
        } else {
            panic!("Not a Magic card")
        };

        assert!(
            !card.types.is_empty(),
            "Card {} should have types",
            card.name
        );
    }

    let artifacts = r
        .search_cards(
            CardSearchFilters {
                types: Some(vec!["Artifact".to_string()]),
                ..Default::default()
            },
            None,
            Some(5),
        )
        .await?;

    assert!(!artifacts.is_empty(), "Should find at least one artifact");

    for card in artifacts {
        let card = if let Card::Magic(card) = card {
            card
        } else {
            panic!("Not a Magic card")
        };

        assert!(
            !card.types.is_empty(),
            "Card {} should have types",
            card.name
        );
    }

    Ok(())
}

#[tokio::test]
#[ignore]
async fn test_search_by_subtypes() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem::new()?;

    let elves = r
        .search_cards(
            CardSearchFilters {
                subtypes: Some(vec!["Elf".to_string()]),
                ..Default::default()
            },
            None,
            Some(5),
        )
        .await?;

    assert!(!elves.is_empty(), "Should find at least one elf");

    for card in elves {
        let card = if let Card::Magic(card) = card {
            card
        } else {
            panic!("Not a Magic card")
        };

        assert!(
            !card.subtypes.is_empty(),
            "Card {} should have subtypes",
            card.name
        );
    }

    let wizards = r
        .search_cards(
            CardSearchFilters {
                subtypes: Some(vec!["Wizard".to_string()]),
                ..Default::default()
            },
            None,
            Some(5),
        )
        .await?;

    assert!(!wizards.is_empty(), "Should find at least one wizard");

    for card in wizards {
        let card = if let Card::Magic(card) = card {
            card
        } else {
            panic!("Not a Magic card")
        };

        assert!(
            !card.subtypes.is_empty(),
            "Card {} should have subtypes",
            card.name
        );
    }

    Ok(())
}

#[tokio::test]
#[ignore]
async fn test_search_by_supertypes() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem::new()?;

    let legendary = r
        .search_cards(
            CardSearchFilters {
                supertypes: Some("Legendary".to_string()),
                ..Default::default()
            },
            None,
            Some(5),
        )
        .await?;

    assert!(
        !legendary.is_empty(),
        "Should find at least one legendary card"
    );

    for card in legendary {
        let card = if let Card::Magic(card) = card {
            card
        } else {
            panic!("Not a Magic card")
        };

        assert!(
            !card.supertypes.is_empty(),
            "Card {} should have supertypes",
            card.name
        );
    }

    let basic = r
        .search_cards(
            CardSearchFilters {
                supertypes: Some("Basic".to_string()),
                ..Default::default()
            },
            None,
            Some(5),
        )
        .await?;

    assert!(!basic.is_empty(), "Should find at least one basic land");

    for card in basic {
        let card = if let Card::Magic(card) = card {
            card
        } else {
            panic!("Not a Magic card")
        };

        assert!(
            !card.supertypes.is_empty(),
            "Card {} should have supertypes",
            card.name
        );
    }

    Ok(())
}

#[tokio::test]
#[ignore]
async fn test_search_by_multiple_types() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem::new()?;

    let creatures_artifacts = r
        .search_cards(
            CardSearchFilters {
                types: Some(vec!["Creature".to_string(), "Artifact".to_string()]),
                ..Default::default()
            },
            None,
            Some(5),
        )
        .await?;

    assert!(
        !creatures_artifacts.is_empty(),
        "Should find at least one creature or artifact"
    );

    for card in creatures_artifacts {
        let card = if let Card::Magic(card) = card {
            card
        } else {
            panic!("Not a Magic card")
        };

        assert!(
            !card.types.is_empty(),
            "Card {} should have types",
            card.name
        );
    }

    Ok(())
}

#[tokio::test]
#[ignore]
async fn test_search_by_combined_filters() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem::new()?;

    let legendary_creatures = r
        .search_cards(
            CardSearchFilters {
                types: Some(vec!["Creature".to_string()]),
                subtypes: Some(vec!["Elf".to_string()]),
                supertypes: Some("Legendary".to_string()),
                ..Default::default()
            },
            None,
            Some(5),
        )
        .await?;

    assert!(
        !legendary_creatures.is_empty(),
        "Should find at least one legendary elf creature"
    );

    for card in legendary_creatures {
        let card = if let Card::Magic(card) = card {
            card
        } else {
            panic!("Not a Magic card")
        };

        assert!(
            !card.types.is_empty(),
            "Card {} should have types",
            card.name
        );
        assert!(
            !card.subtypes.is_empty(),
            "Card {} should have subtypes",
            card.name
        );
        assert!(
            !card.supertypes.is_empty(),
            "Card {} should have supertypes",
            card.name
        );
    }

    Ok(())
}

#[tokio::test]
#[ignore]
async fn test_get_random_card() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem::new()?;

    let card = r.get_random_card().await?;
    assert!(
        card.is_some(),
        "Scryfall should always return a random card"
    );
    let card = if let Card::Magic(card) = card.unwrap() {
        card
    } else {
        panic!("Not a Magic card")
    };
    assert!(!card.name.is_empty());
    assert!(!card.id.is_empty());

    Ok(())
}

#[tokio::test]
#[ignore]
async fn test_get_random_card_varies() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem::new()?;

    let mut names = std::collections::HashSet::new();
    for _ in 0..5 {
        let card = r.get_random_card().await?.expect("expected a card");
        if let Card::Magic(card) = card {
            names.insert(card.name);
        }
    }
    assert!(
        names.len() > 1,
        "expected varying random cards, got {names:?}"
    );

    Ok(())
}

/// Live regression test for the reported bug: searching for a modal DFC by
/// name used to come back empty because `parse_card` required a top-level
/// `oracle_text` that Scryfall omits for multi-faced cards.
#[tokio::test]
#[ignore]
async fn search_finds_modal_double_faced_card() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem::new()?;

    let results = r
        .search_cards(
            CardSearchFilters {
                name: Some("Birgi, God of Storytelling".to_string()),
                ..Default::default()
            },
            None,
            None,
        )
        .await?;

    assert!(!results.is_empty(), "expected to find Birgi");
    for result in &results {
        let Card::Magic(card) = result else {
            panic!("Not a Magic card")
        };
        assert!(card.name.starts_with("Birgi, God of Storytelling"));
        assert!(!card.text.is_empty(), "oracle text should not be empty");
    }

    Ok(())
}

/// Live regression test: each printing/art of a card is returned as its own
/// search result (distinct id), not collapsed to a single art per name.
#[tokio::test]
#[ignore]
async fn search_returns_every_printing_separately() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem::new()?;

    let results = r
        .search_cards(
            CardSearchFilters {
                name: Some("Birgi, God of Storytelling".to_string()),
                ..Default::default()
            },
            None,
            None,
        )
        .await?;

    assert!(
        results.len() > 1,
        "expected multiple printings of Birgi, got {}",
        results.len()
    );
    let ids: std::collections::HashSet<String> = results
        .iter()
        .filter_map(|c| match c {
            Card::Magic(card) => Some(card.id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        ids.len(),
        results.len(),
        "each printing should have a distinct id"
    );

    Ok(())
}

#[tokio::test]
#[ignore]
async fn test_get_sets() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem::new()?;

    let sets = r.get_sets().await?;

    assert!(!sets.is_empty());
    assert!(sets.iter().any(|s| s.code == "khm"));

    Ok(())
}

#[tokio::test]
#[ignore]
async fn test_bulk_search_cards() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem::new()?;

    let results = r
        .bulk_search_cards(vec![
            ("khm".to_string(), "123".to_string()),
            ("lea".to_string(), "1".to_string()),
            ("zzzz".to_string(), "999".to_string()),
        ])
        .await?;

    assert_eq!(results.len(), 2, "unmatched identifier should be dropped");
    assert!(
        results
            .iter()
            .any(|(set, number, _)| set == "khm" && number == "123")
    );
    assert!(
        results
            .iter()
            .any(|(set, number, _)| set == "lea" && number == "1")
    );

    Ok(())
}

#[tokio::test]
#[ignore]
async fn test_bulk_search_cards_empty() -> eyre::Result<()> {
    let r = ScryfallRetrievalSystem::new()?;
    let results = r.bulk_search_cards(vec![]).await?;
    assert!(results.is_empty());
    Ok(())
}

#[test]
fn parses_game_changer_flag() {
    assert!(!as_magic(parse_fixture(LIGHTNING_BOLT)).is_game_changer);

    let mut value: Value = serde_json::from_str(LIGHTNING_BOLT).unwrap();
    value["game_changer"] = Value::Bool(true);
    let card = as_magic(parse_card(value.as_object().unwrap()).unwrap());
    assert!(card.is_game_changer);
}
