import type { components } from './generated/api';

/** Same as T, but the given keys become optional instead of required. */
export type PartialBy<T, K extends keyof T> = Omit<T, K> & Partial<Pick<T, K>>;

export type Theme = string;
// 'art' is for collections and decks (image-only tiles, copies stacked);
// elsewhere it falls back to 'grid'.
export type ViewMode = 'grid' | 'list' | 'art';
export type Provider = 'MagicSQLite' | 'RiftboundSQLite' | 'PokemonSQLite' | 'Scryfall';

export type Collection = components['schemas']['CollectionListEntry'];
export type CollectionKind = components['schemas']['APICollectionKind'];

export function isDeck(collection: { kind: CollectionKind }): boolean {
	return collection.kind === 'deck';
}

// Raw response from /api/deck/{id}/cards: no card details, one row per (uuid, finish, board).
// Carries the same owned/wanted pair as a collection entry, plus the board it sits on.
export type DeckEntry = components['schemas']['DeckCard'];

/** A deck entry merged with its card detail fields, ready to render. */
export interface DeckCard extends PartialBy<DeckEntry, 'timeAdded' | 'timeUpdated' | 'provider' | 'finish' | 'board'> {
	name: string;
	image?: string;
	setCode?: string;
	collectorNumber?: string;
	rarity?: string;
	imageUrl?: string;
	finishes?: string[];
	foilStyle?: string | null;
	// The rest of the card's detail is spread onto the row as well; these are the fields the
	// deck page sorts and flags by. Which of them is present depends on the game.
	/** MTG */
	colors?: string[];
	/** MTG */
	manaValue?: number;
	/** MTG: format → "Legal" / "Banned" / "Restricted" / … */
	legalities?: Record<string, string>;
	/** MTG */
	isGameChanger?: boolean;
	/** Riftbound */
	domains?: string[];
	/** Pokemon */
	energyTypes?: string[];
}

export type CardAvailability = components['schemas']['CardAvailability'];
export type DeckMeta = components['schemas']['DeckMeta'];

/**
 * One zone of a deck. Names are free-form and user-editable, so they are shown
 * verbatim rather than mapped through a label table; the server also decides
 * the order, which is why these come from the API instead of the card rows.
 */
export type DeckBoard = components['schemas']['DeckBoard'];

/** Which way a card transfer between a collection and a deck board goes. */
export type TransferDirection = components['schemas']['DeckCardTransfer']['direction'];

/** How many of a deck's slots a row fills: owned and wanted overlap, so never their sum. */
export function deckSlots(card: { quantity: number; wantQuantity: number }): number {
	return Math.max(card.quantity, card.wantQuantity);
}

/** How the deck page orders the cards on each board. `added` is the server's order. */
export type DeckSort = 'added' | 'name' | 'colour' | 'manaValue';

export const deckSorts: { value: DeckSort; label: string }[] = [
	{ value: 'added', label: 'Date added' },
	{ value: 'name', label: 'Name' },
	{ value: 'colour', label: 'Colour' },
	{ value: 'manaValue', label: 'Mana value' }
];

const MTG_COLOUR_ORDER = ['White', 'Blue', 'Black', 'Red', 'Green'];

/**
 * Where a card falls when sorting by colour, as [group, tiebreak]. MTG goes the usual way round
 * the colour pie: the five mono colours in WUBRG order, then multicolour (fewest colours first),
 * then colourless. Riftbound domains and Pokemon energy types have no such order, so they sort
 * alphabetically by their combination.
 */
function colourKey(card: DeckCard): [number, string] {
	if (card.colors) {
		const colours = card.colors.filter((c) => MTG_COLOUR_ORDER.includes(c));
		if (colours.length === 0) return [MTG_COLOUR_ORDER.length + 1, ''];
		const indices = colours.map((c) => MTG_COLOUR_ORDER.indexOf(c)).sort();
		if (indices.length === 1) return [indices[0], ''];
		return [MTG_COLOUR_ORDER.length, `${indices.length}:${indices.join('')}`];
	}
	const other = card.domains ?? card.energyTypes;
	if (other?.length) return [0, [...other].sort().join(',')];
	return [MTG_COLOUR_ORDER.length + 1, ''];
}

function byName(a: DeckCard, b: DeckCard): number {
	return (a.name ?? '').localeCompare(b.name ?? '');
}

/** A sorted copy of `cards`. Ties fall back to the name, so equal keys still read in order. */
export function sortDeckCards(cards: DeckCard[], sort: DeckSort): DeckCard[] {
	if (sort === 'added') return cards;
	const out = cards.slice();
	if (sort === 'name') return out.sort(byName);
	if (sort === 'manaValue') {
		// A card with no mana value (a land has 0; another game's card has none) goes last
		const mv = (c: DeckCard) => c.manaValue ?? Number.POSITIVE_INFINITY;
		return out.sort((a, b) => mv(a) - mv(b) || byName(a, b));
	}
	return out.sort((a, b) => {
		const [ga, ta] = colourKey(a);
		const [gb, tb] = colourKey(b);
		return ga - gb || ta.localeCompare(tb) || (a.manaValue ?? 0) - (b.manaValue ?? 0) || byName(a, b);
	});
}

/** The formats a card is banned in, by display name; empty for a card without legalities. */
export function bannedFormats(card: { legalities?: Record<string, string> }): string[] {
	return Object.entries(card.legalities ?? {})
		.filter(([, status]) => status.toLowerCase() === 'banned')
		.map(([format]) => legalityFormats.find((f) => f.value === format.toLowerCase())?.label ?? format);
}

/** Identifies one deck row: a card, in one finish, on one board. */
export function deckRowKey(card: { id: string; finish?: string | null; board?: string | null }): string {
	return `${card.id}:${card.finish ?? ''}:${card.board ?? ''}`;
}

export type SystemInfo = components['schemas']['SystemInfo'];
// One way a system can collapse search results that share a card (MTG: prints / cards / art).
export type UniqueMode = components['schemas']['APIUniqueMode'];
export type DownloadProgress = components['schemas']['DownloadProgressInfo'];
export type CardIdentifiers = components['schemas']['APICardIdentifiers'];
export type MtgCard = components['schemas']['APICard'];
export type RiftboundCard = components['schemas']['APIRiftboundCard'];
export type PokemonCard = components['schemas']['APIPokemonCard'];
export type PluginCardWire = components['schemas']['PluginCard'];

/** Search-result shape for a third-party plugin card (see retrieval::systems::plugin
 *  and the `dummy-plugin` example crate). Not addable to a collection — collections
 *  are built around the closed Magic/Riftbound/Pokemon `Card` enum on the server,
 *  so a plugin-sourced card has nowhere to be stored yet. */
export type PluginResultCard = {
	id: string;
	name: string;
	setCode?: string;
	setName?: string;
	collectorNumber?: string;
	description?: string;
	image?: string;
	rarity?: string;
	/** The plugin's freeform, domain-specific fields (e.g. "author"). Absent when empty. */
	extra?: Record<string, string>;
	/** Name of the plugin this card came from — distinguishes it from a real system. */
	provider: string;
};

export type AnyCard = MtgCard | RiftboundCard | PokemonCard | PluginResultCard;

// Raw response from /api/collection/cards/{id}/list — no card details.
// One row per (uuid, finish): a card owned in two finishes (e.g. nonfoil +
// foil) is two entries sharing the same `id`. See `CardGroup`/`groupByCard`
// below for how the UI puts those back together as "one card, several
// finishes".
export type CollectionEntry = components['schemas']['CollectionCard'];

// CollectionEntry merged with card detail fields
export interface CollectionCard extends PartialBy<CollectionEntry, 'timeAdded' | 'provider' | 'wantQuantity' | 'finish'> {
	image?: string;
	name: string;
	setCode?: string;
	collectorNumber?: string;
	rarity?: string;
	artist?: string;
	text?: string;
	colorIdentity?: string[];
	cardIdentifiers?: CardIdentifiers;
	types?: string[];
	supertypes?: string[];
	subtypes?: string[];
	domain?: string;
	imageUrl?: string;
	energyTypes?: string[];
	// Plugin cards only: the plugin's freeform `extra` fields, shown as-is in
	// the card detail.
	extra?: Record<string, string>;
	mtGCard?: MtgCard;
	// The finishes this card is actually printed in — mtgjson's for MTG
	// (e.g. ["nonfoil", "foil"], sometimes "etched") or the scraped
	// `variants` for Pokemon (e.g. ["Normal", "Reverse Holofoil"]). Drives
	// which finishes the "add another version" picker offers. Absent for
	// games with no such catalog data yet (Riftbound).
	finishes?: string[];
	// MTG only: the printing's special foil treatment, see `finishLabel`.
	foilStyle?: string | null;
}

// One card (by uuid), grouped back together from its individual per-finish
// `CollectionCard` rows. `entries` holds every finish actually present
// (quantity or want > 0 on the "" row); the group's own top-level fields
// (name, image, quantity, finish, ...) mirror one representative entry —
// prefer the "" (default) finish since that's where `wantQuantity` lives.
export interface CardGroup extends CollectionCard {
	entries: CollectionCard[];
}

export function groupByCard(cards: CollectionCard[]): CardGroup[] {
	const order: string[] = [];
	const byId = new Map<string, CollectionCard[]>();
	for (const c of cards) {
		if (!byId.has(c.id)) { byId.set(c.id, []); order.push(c.id); }
		byId.get(c.id)!.push(c);
	}
	return order.map(id => {
		const entries = byId.get(id)!;
		const primary = entries.find(e => !e.finish) ?? entries[0];
		return { ...primary, entries };
	});
}

// Human label for a finish value — "" (the default/primary finish) reads
// as "Normal", anything else is title-cased as-is (MTG's "foil"/"etched",
// a Pokemon variant like "reverse holo", ...). Pass the card when there is
// one: an MTG printing with a special foil treatment (`foilStyle`, e.g.
// "Surge Foil") names its "foil" finish after it.
export function finishLabel(finish: string, card?: object | null): string {
	if (!finish) return 'Normal';
	if (finish === 'foil') {
		const style = (card as { foilStyle?: string | null } | null | undefined)?.foilStyle;
		if (style) return style;
	}
	return finish.charAt(0).toUpperCase() + finish.slice(1);
}

// Maps a catalog finish value (mtgjson's "nonfoil", Pokemon's "Normal", or
// another game's own finish name) to gathers' internal convention, where ""
// means the default/primary finish.
export function toInternalFinish(catalogFinish: string): string {
	const lower = catalogFinish.toLowerCase();
	return lower === 'nonfoil' || lower === 'normal' ? '' : catalogFinish;
}

// A card's own catalog finishes (MTG, Pokemon — see `CollectionCard.finishes`),
// mapped to gathers' internal finish values. Empty when the game has no such
// catalog data yet (Riftbound).
export function catalogFinishes(card: { finishes?: string[] }): string[] {
	return (card.finishes ?? []).map(toInternalFinish);
}

// Finishes that could still be added to this card group — only those in its
// own `finishes` catalog data. A card with none (Riftbound, plugins) has
// nothing to offer: there's no known second finish to add, so no
// "+ version" option. Already-owned finishes (quantity > 0) are excluded.
export function availableFinishesToAdd(group: CardGroup): string[] {
	const owned = new Set(group.entries.filter(e => (e.quantity ?? 0) > 0).map(e => e.finish ?? ''));
	const catalog = catalogFinishes(group);
	const seen = new Set<string>();
	return catalog.filter(f => {
		if (owned.has(f) || seen.has(f)) return false;
		seen.add(f);
		return true;
	});
}

export type CardSet = components['schemas']['Set'];
export type SystemMeta = components['schemas']['APISystemMeta'];
// The path segment of each game's API (`/api/{game}/...`).
export type GameKey = 'mtg' | 'riftbound' | 'pokemon';

export interface SearchFilters {
	// Collection views only: restrict to a single card game's provider (e.g.
	// 'MagicSQLite', 'RiftboundSQLite', 'PokemonSQLite'). '' = all games.
	provider: string;
	name: string;
	setCode: string;
	artist: string;
	text: string;
	rarity: string;
	collectorNumber: string;
	colorIdentities: string[];
	domains: string[];
	energyTypes: string[];
	// Pokemon-only: exact National Pokédex number match.
	pokedex: string;
	// Card types (from the game's `SystemMeta.card_types`); a card matching
	// any one of them is kept.
	cardTypes: string[];
	// Finishes / foil styles (from the game's `SystemMeta.finishes`, e.g.
	// "Foil", "Surge Foil", "Reverse Holofoil"); a card in any one of them is
	// kept. In a collection this is each entry's own finish.
	finishes: string[];
	sortBy: string;
	sortOrder: 'Asc' | 'Desc';
	// How results sharing a card are collapsed — one of the active system's
	// `unique_modes` ids. '' = that system's default (its first mode).
	unique: string;
	// MTG-only advanced filters
	manaValueMin: string;
	manaValueMax: string;
	colors: string[];
	keywords: string;
	power: string;
	toughness: string;
	loyalty: string;
	defense: string;
	isReserved: TriState;
	isPromo: TriState;
	isReprint: TriState;
	isFullArt: TriState;
	borderColor: string;
	legalIn: string;
}

// '' = don't filter, 'true'/'false' = require present/absent
export type TriState = '' | 'true' | 'false';

export type CardPrices = components['schemas']['CardPrices'];

// True when a card group is tracked purely as a wishlist entry — none of
// its finishes owned yet, only a desired quantity.
export function isWantOnly(group: CardGroup): boolean {
	return group.entries.every(e => (e.quantity ?? 0) === 0) && (group.wantQuantity ?? 0) > 0;
}

export function rarityClass(r?: string): string {
	if (!r) return '';
	return `rarity rarity-${r[0].toUpperCase()}`;
}

// Shared filter chip option lists (color identity, Riftbound domains, Pokemon energy types)
export const colorOptions = [
	{ value: 'White', label: 'W' },
	{ value: 'Blue', label: 'U' },
	{ value: 'Black', label: 'B' },
	{ value: 'Red', label: 'R' },
	{ value: 'Green', label: 'G' }
];

// Exact enum values from APICardDomain
export const riftboundDomains = ['Calm', 'Chaos', 'Fury', 'Mind', 'Body', 'Order', 'Colorless'];

// Exact enum values from APIEnergyType (skip 'Energy' — not useful for filtering)
export const pokemonEnergyTypes = [
	'Fire', 'Water', 'Grass', 'Lightning', 'Psychic',
	'Fighting', 'Darkness', 'Metal', 'Dragon', 'Fairy', 'Colorless'
];

// Toggle `value` in/out of a string list, returning a new array
export function toggleInList(list: string[], value: string): string[] {
	return list.includes(value) ? list.filter(v => v !== value) : [...list, value];
}

export type ValueBreakdown = components['schemas']['CollectionValueBreakdown'];
export type Settings = components['schemas']['ServerConfig'];
export type EnvOverride = components['schemas']['EnvOverride'];
export type PriceSourceOption = components['schemas']['PriceSourceOption'];
export type PluginConfig = components['schemas']['PluginConfig'];
export type System = components['schemas']['Systems'];

export function defaultFilters(): SearchFilters {
	return {
		provider: '',
		name: '',
		setCode: '',
		artist: '',
		text: '',
		rarity: '',
		collectorNumber: '',
		colorIdentities: [],
		domains: [],
		energyTypes: [],
		pokedex: '',
		cardTypes: [],
		finishes: [],
		sortBy: 'Name',
		sortOrder: 'Asc',
		unique: '',
		manaValueMin: '',
		manaValueMax: '',
		colors: [],
		keywords: '',
		power: '',
		toughness: '',
		loyalty: '',
		defense: '',
		isReserved: '',
		isPromo: '',
		isReprint: '',
		isFullArt: '',
		borderColor: '',
		legalIn: ''
	};
}

// mtgjson `cardLegalities` format columns — must match retrieval::LEGALITY_FORMATS server-side.
export const legalityFormats: { value: string; label: string }[] = [
	{ value: 'standard', label: 'Standard' },
	{ value: 'pioneer', label: 'Pioneer' },
	{ value: 'modern', label: 'Modern' },
	{ value: 'legacy', label: 'Legacy' },
	{ value: 'vintage', label: 'Vintage' },
	{ value: 'commander', label: 'Commander' },
	{ value: 'paupercommander', label: 'Pauper Commander' },
	{ value: 'pauper', label: 'Pauper' },
	{ value: 'brawl', label: 'Brawl' },
	{ value: 'standardbrawl', label: 'Standard Brawl' },
	{ value: 'alchemy', label: 'Alchemy' },
	{ value: 'historic', label: 'Historic' },
	{ value: 'timeless', label: 'Timeless' },
	{ value: 'gladiator', label: 'Gladiator' },
	{ value: 'penny', label: 'Penny Dreadful' },
	{ value: 'duel', label: 'Duel Commander' },
	{ value: 'oathbreaker', label: 'Oathbreaker' },
	{ value: 'predh', label: 'PreDH' },
	{ value: 'premodern', label: 'Premodern' },
	{ value: 'oldschool', label: 'Old School' },
	{ value: 'future', label: 'Future' },
	{ value: 'tlr', label: 'The List' }
];

// Known mtgjson `borderColor` values.
export const borderColors = ['black', 'white', 'borderless', 'silver', 'gold', 'yellow'];

export function cardImageUrl(card: CollectionCard | MtgCard | RiftboundCard | PokemonCard | PluginResultCard): string {
	// Riftbound, Pokemon, and plugin cards store image URL directly
	const directImage = (card as CollectionCard | RiftboundCard | PokemonCard | PluginResultCard).image;
	if (directImage) return directImage;
	// MTG cards use Scryfall identifiers
	const ids = (card as CollectionCard).cardIdentifiers ?? (card as MtgCard).cardIdentifiers;
	if (ids?.scryfallId) {
		return `https://api.scryfall.com/cards/${ids.scryfallId}?format=image`;
	}
	return '';
}
