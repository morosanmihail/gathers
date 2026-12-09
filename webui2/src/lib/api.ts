import type {
	Collection,
	SystemInfo,
	CollectionEntry,
	CollectionCard,
	MtgCard,
	RiftboundCard,
	PokemonCard,
	PluginCardWire,
	PluginResultCard,
	GameKey,
	SystemMeta,
	SearchFilters,
	CardPrices,
	ValueBreakdown,
	Settings,
	EnvOverride,
	PriceSourceOption,
	PartialBy,
	CollectionKind,
	DeckEntry,
	DeckCard,
	DeckBoard,
	TransferDirection,
	DeckMeta,
	CardAvailability
} from './types';
import type { components } from './generated/api';
import { demoAlert } from './demoAlert.svelte';

const PAGE_SIZE = 24;

// Generic TTL-keyed cache — backs both the long-lived general cache (system
// info, collections, sets) and the short-lived stats cache (count + value).
function ttlCache(ttlMs: number) {
	const store: Map<string, { data: unknown; ts: number }> = new Map();
	return {
		get<T>(key: string, fetcher: () => Promise<T>): Promise<T> {
			const entry = store.get(key);
			if (entry && Date.now() - entry.ts < ttlMs) return Promise.resolve(entry.data as T);
			return fetcher().then(data => { store.set(key, { data, ts: Date.now() }); return data; });
		},
		delete(key: string) { store.delete(key); },
		clear() { store.clear(); },
		keys() { return store.keys(); }
	};
}

// General TTL cache (system info, collections, sets)
const cache = ttlCache(5 * 60 * 1000);

// Long-lived card detail cache (cards don't change)
const cardDetailCache: Map<string, MtgCard | RiftboundCard | PokemonCard | PluginResultCard> = new Map();

// Plugin providers that just failed a bulk lookup (disabled, not running,
// timing out), keyed by provider -> retry-after timestamp. While cooling down
// we skip the request entirely, so every page/filter change doesn't re-pay
// the failure (or timeout) for cards that can't be hydrated anyway.
const PLUGIN_RETRY_COOLDOWN_MS = 30_000;
const pluginCooldownUntil: Map<string, number> = new Map();

// Concurrent lookups for the same provider + ids share one request.
const inflightDetails: Map<string, Promise<void>> = new Map();

// Per-card price cache keyed by `provider:id` — prices change rarely within a session
const priceCache: Map<string, CardPrices> = new Map();

// Purchase history cache keyed by `collection:cardId` — invalidated on mutation
const purchaseHistoryCache: Map<string, PurchaseHistoryEntry[]> = new Map();

// Collection stats cache (count + value) — short TTL, invalidated on mutation
const statsCache = ttlCache(60 * 1000);
const cachedStats = statsCache.get;

export function invalidateCollectionStats(collection?: string) {
	if (!collection) { statsCache.clear(); return; }
	for (const k of statsCache.keys()) {
		if (k.startsWith(`stats:${collection}`)) statsCache.delete(k);
	}
	purchaseHistoryCache.forEach((_, k) => {
		if (k.startsWith(`${collection}:`)) purchaseHistoryCache.delete(k);
	});
}

function invalidatePurchaseHistory(collection: string) {
	for (const k of purchaseHistoryCache.keys()) {
		if (k.startsWith(`${collection}:`)) purchaseHistoryCache.delete(k);
	}
}

async function fetchJSON<T>(url: string, options?: RequestInit): Promise<T> {
	const res = await fetch(url, options);
	if (!res.ok) {
		// Try to extract a human-readable error message from the response body
		const body = await res.json().catch(() => null) as { error?: string } | null;
		if (res.status === 403 && body?.error === 'Disabled in demo mode') {
			demoAlert.show();
		}
		throw new Error(body?.error ?? `${res.status} ${res.statusText}`);
	}
	// 204 No Content — return undefined cast to T
	if (res.status === 204) return undefined as unknown as T;
	return res.json();
}

const cachedFetch = cache.get;

export function invalidateCache(prefix?: string) {
	if (!prefix) { cache.clear(); return; }
	for (const key of cache.keys()) {
		if (key.startsWith(prefix)) cache.delete(key);
	}
}

// System
export async function getSystemInfo(): Promise<SystemInfo> {
	return cachedFetch('system', () => fetchJSON<SystemInfo>('/api/system'));
}

export function invalidateSystemInfo() {
	invalidateCache('system');
}

// Collections
export async function listCollections(): Promise<Collection[]> {
	return cachedFetch('collections', () => fetchJSON<Collection[]>('/api/collection/list'));
}

export async function addCollection(id: string, kind: CollectionKind = 'collection'): Promise<void> {
	await fetchJSON('/api/collection/add', {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify({ id, kind })
	});
	invalidateCache('collections');
}

export async function renameCollection(oldId: string, newId: string): Promise<void> {
	await fetchJSON(`/api/collection/rename/${encodeURIComponent(oldId)}`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify({ new_id: newId })
	});
	invalidateCache('collections');
}

export async function deleteCollection(id: string, keepCardsIn = ''): Promise<void> {
	const keep = keepCardsIn ? `?keepCardsInCollection=${encodeURIComponent(keepCardsIn)}` : '';
	await fetchJSON(`/api/collection/remove/${encodeURIComponent(id)}${keep}`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' }
	});
	invalidateCache('collections');
}

// Decks
//
// A deck's cards come from /api/deck rather than /api/collection; its identity (create, rename,
// delete, list) is still a collection concern, so the functions above cover it. See `deck_routes`
// on the server for why the two are split.

export async function getDeckCards(deck: string): Promise<DeckCard[]> {
	const entries = await fetchJSON<DeckEntry[]>(`/api/deck/cards/${encodeURIComponent(deck)}/list`);
	return enrichDeckEntries(entries);
}

/**
 * How many cards a deck holds, counting copies rather than distinct cards:
 * a deck is described by how many cards are in it. A card counts the greater
 * of its owned and wanted copies, not their sum.
 *
 * Cached alongside the collection counts, and answered by the server, so the
 * overview doesn't download every deck's card list to size it.
 */
export async function getDeckCardCount(deck: string): Promise<number> {
	const key = `stats:${deck}:count:`;
	return cachedStats(key, () =>
		fetchJSON(`/api/deck/cards/${encodeURIComponent(deck)}/count`)
	);
}

/**
 * What a deck's cards are worth. `total_value` prices the copies it has; `wanted_value` prices
 * only those still missing (wanted beyond what it has), so it's what completing the deck costs.
 *
 * Keyed apart from a collection's value, so the same name converted from one to the other can't
 * be answered from the other's entry.
 */
export async function getDeckValue(deck: string): Promise<ValueBreakdown | null> {
	return cachedStats(`stats:${deck}:deck_value`, () =>
		fetchJSON<ValueBreakdown>(`/api/deck/cards/${encodeURIComponent(deck)}/value_breakdown`).catch(() => null)
	);
}

/**
 * Changes one card's owned and wanted counts on one board.
 *
 * Additive with respect to ownership: this never changes what any collection
 * says is owned. `transferDeckCard` is for copies that actually move.
 *
 * An empty board means the deck's first one, which the server fills in.
 */
export async function adjustDeckCard(
	deck: string,
	id: string,
	finish: string,
	board: string,
	quantity: number,
	provider?: string,
	wantQuantity = 0
): Promise<void> {
	await fetchJSON(`/api/deck/cards/${encodeURIComponent(deck)}/adjust`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify({
			id,
			finish,
			board,
			quantity,
			wantQuantity,
			...(provider ? { provider } : {})
		})
	});
	invalidateCollectionStats(deck);
}

export async function moveDeckCard(
	deck: string,
	id: string,
	finish: string,
	fromBoard: string,
	toBoard: string,
	quantity: number,
	wantQuantity = 0
): Promise<DeckEntry[]> {
	return fetchJSON(`/api/deck/cards/${encodeURIComponent(deck)}/move`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify({ id, finish, fromBoard, toBoard, quantity, wantQuantity })
	});
}

/**
 * Moves copies between a collection and one of a deck's boards.
 *
 * A transfer, unlike `adjustDeckCard`: the copies leave the collection.
 * Returns how many actually moved, which the server caps at what the source
 * holds.
 */
export async function transferDeckCard(
	deck: string,
	collection: string,
	id: string,
	finish: string,
	board: string,
	direction: TransferDirection,
	quantity = 1
): Promise<number> {
	const result = await fetchJSON<{ moved: number }>(
		`/api/deck/cards/${encodeURIComponent(deck)}/transfer`,
		{
			method: 'POST',
			headers: { 'Content-Type': 'application/json' },
			body: JSON.stringify({ id, finish, collection, board, direction, quantity })
		}
	);
	invalidateCollectionStats(deck);
	invalidateCollectionStats(collection);
	return result.moved;
}

// Boards
//
// Names are free-form and the order is the user's, so each of these hands back the deck's whole
// board list rather than leaving the client to work out what changed.

export async function getDeckBoards(deck: string): Promise<DeckBoard[]> {
	return fetchJSON(`/api/deck/boards/${encodeURIComponent(deck)}`);
}

export async function addDeckBoard(deck: string, board: string): Promise<DeckBoard[]> {
	return fetchJSON(`/api/deck/boards/${encodeURIComponent(deck)}`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify({ board })
	});
}

export async function renameDeckBoard(
	deck: string,
	from: string,
	to: string
): Promise<DeckBoard[]> {
	return fetchJSON(`/api/deck/boards/${encodeURIComponent(deck)}`, {
		method: 'PUT',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify({ from, to })
	});
}

/** Removes a board and every card on it. */
export async function deleteDeckBoard(deck: string, board: string): Promise<DeckBoard[]> {
	const boards = await fetchJSON<DeckBoard[]>(
		`/api/deck/boards/${encodeURIComponent(deck)}/${encodeURIComponent(board)}`,
		{ method: 'DELETE' }
	);
	invalidateCollectionStats(deck);
	return boards;
}

export async function reorderDeckBoards(deck: string, boards: string[]): Promise<DeckBoard[]> {
	return fetchJSON(`/api/deck/boards/${encodeURIComponent(deck)}/order`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify({ boards })
	});
}

/** Converts a collection to a deck or back, carrying its cards across. */
export async function setCollectionKind(id: string, kind: CollectionKind): Promise<void> {
	await fetchJSON(`/api/collection/kind/${encodeURIComponent(id)}`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify({ kind })
	});
	invalidateCollectionStats(id);
}

export async function getDeckMeta(deck: string): Promise<DeckMeta> {
	return fetchJSON(`/api/deck/meta/${encodeURIComponent(deck)}`);
}

export async function setDeckMeta(deck: string, meta: DeckMeta): Promise<DeckMeta> {
	return fetchJSON<DeckMeta>(`/api/deck/meta/${encodeURIComponent(deck)}`, {
		method: 'PUT',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify(meta)
	});
}

/**
 * Where the copies of each card currently are: owned, committed to built
 * decks, and which decks those are. Asked once per list rather than per row.
 */
export async function getCardAvailability(ids: string[]): Promise<Record<string, CardAvailability>> {
	if (ids.length === 0) return {};
	const results = await fetchJSON<CardAvailability[]>('/api/cards/availability', {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify({ ids })
	});
	return Object.fromEntries(results.map(a => [a.id, a]));
}

// Collection cards — raw entries (id + quantities only)
async function getRawCollectionEntries(
	collection: string,
	page: number,
	sortBy = '',
	sortOrder = 'Asc',
	provider = ''
): Promise<CollectionEntry[]> {
	const params = new URLSearchParams({
		offset: String((page - 1) * PAGE_SIZE),
		limit: String(PAGE_SIZE)
	});
	if (sortBy) params.set('sort_by', sortBy);
	if (sortOrder !== 'Asc') params.set('sort_order', sortOrder);
	if (provider) params.set('provider', provider);
	return fetchJSON(`/api/collection/cards/${encodeURIComponent(collection)}/list?${params}`);
}

async function getRawSearchEntries(
	collection: string,
	filters: SearchFilters,
	page: number
): Promise<CollectionEntry[]> {
	const params = new URLSearchParams({
		offset: String((page - 1) * PAGE_SIZE),
		limit: String(PAGE_SIZE)
	});
	if (filters.provider) params.set('provider', filters.provider);
	return fetchJSON(`/api/collection/cards/${encodeURIComponent(collection)}/search?${params}`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify(buildSearchBody(filters))
	});
}

// Bulk card detail lookup — batches IDs and caches results
async function fetchCardDetails(
	ids: string[],
	provider: string
): Promise<Record<string, MtgCard | RiftboundCard | PokemonCard | PluginResultCard>> {
	const missing = ids.filter(id => !cardDetailCache.has(`${provider}:${id}`));
	const coolingDown = provider.startsWith('plugin-') && (pluginCooldownUntil.get(provider) ?? 0) > Date.now();
	if (missing.length > 0 && !coolingDown) {
		const key = `${provider}|${[...missing].sort().join(',')}`;
		let pending = inflightDetails.get(key);
		if (!pending) {
			pending = loadCardDetails(missing, provider).finally(() => inflightDetails.delete(key));
			inflightDetails.set(key, pending);
		}
		await pending;
	}
	const out: Record<string, MtgCard | RiftboundCard | PokemonCard | PluginResultCard> = {};
	for (const id of ids) {
		const detail = cardDetailCache.get(`${provider}:${id}`);
		if (detail) out[id] = detail;
	}
	return out;
}

async function loadCardDetails(missing: string[], provider: string): Promise<void> {
	try {
		if (provider.startsWith('plugin-')) {
			const name = provider.slice('plugin-'.length);
			const raw = await fetchJSON<Record<string, PluginCardWire>>(
				`/api/plugins/${encodeURIComponent(name)}/cards/by-ids`,
				{
					method: 'POST',
					headers: { 'Content-Type': 'application/json' },
					body: JSON.stringify(missing)
				}
			);
			for (const [id, wire] of Object.entries(raw)) {
				cardDetailCache.set(`${provider}:${id}`, mapPluginCard(name, wire));
			}
		} else {
			const endpoint = provider === 'RiftboundSQLite'
				? '/api/riftbound/cards'
				: provider === 'PokemonSQLite'
				? '/api/pokemon/cards'
				: '/api/mtg/cards';
			// Build ?ids=x&ids=y query
			const params = missing.map(id => `ids=${encodeURIComponent(id)}`).join('&');
			const results = await fetchJSON<Record<string, MtgCard | RiftboundCard | PokemonCard>>(
				`${endpoint}?${params}`
			);
			for (const [id, detail] of Object.entries(results)) {
				cardDetailCache.set(`${provider}:${id}`, detail);
			}
		}
	} catch (err) {
		if (provider.startsWith('plugin-')) {
			pluginCooldownUntil.set(provider, Date.now() + PLUGIN_RETRY_COOLDOWN_MS);
		}
		console.error(`[gathers] fetchCardDetails failed for provider=${provider}:`, err);
	}
}

// Enrich entries with card details, batched by provider
async function enrichEntries(entries: CollectionEntry[]): Promise<CollectionCard[]> {
	// Group by provider
	const byProvider: Record<string, string[]> = {};
	for (const entry of entries) {
		const p = entry.provider || 'MagicSQLite';
		if (!byProvider[p]) byProvider[p] = [];
		byProvider[p].push(entry.id);
	}

	// Fetch details for each provider group in parallel
	const detailMaps = await Promise.all(
		Object.entries(byProvider).map(([provider, ids]) =>
			fetchCardDetails(ids, provider).then(details => ({ provider, details }))
		)
	);

	// Merge into a flat map
	const allDetails: Record<string, MtgCard | RiftboundCard | PokemonCard | PluginResultCard> = {};
	for (const { details } of detailMaps) {
		Object.assign(allDetails, details);
	}

	// Merge entry + details. A plugin provider that's been disabled (or
	// removed) since the card was added can't be hydrated — such a phantom
	// entry would render with no name/image, so hide it instead of showing
	// a blank row. Real systems keep the existing graceful-degradation
	// behavior (blank row, not hidden) since a hydration miss there is far
	// rarer and likely transient rather than "this provider is gone."
	return entries
		.filter(entry => {
			const p = entry.provider || 'MagicSQLite';
			return !(p.startsWith('plugin-') && allDetails[entry.id] === undefined);
		})
		.map(entry => {
			const detail = allDetails[entry.id] ?? {};
			return {
				...detail,
				id: entry.id,
				finish: entry.finish ?? '',
				quantity: entry.quantity,
				wantQuantity: entry.wantQuantity ?? 0,
				collectionId: entry.collectionId,
				timeAdded: entry.timeAdded,
				provider: entry.provider || 'MagicSQLite',
			} as CollectionCard;
		});
}

// Same shape as `enrichEntries`, for deck rows: batch the detail lookup by provider and merge. Kept
// separate rather than generalised because a deck entry carries a board, so neither the input nor
// the output type lines up with the collection version.
async function enrichDeckEntries(entries: DeckEntry[]): Promise<DeckCard[]> {
	const byProvider: Record<string, string[]> = {};
	for (const entry of entries) {
		const p = entry.provider || 'MagicSQLite';
		if (!byProvider[p]) byProvider[p] = [];
		byProvider[p].push(entry.id);
	}

	const detailMaps = await Promise.all(
		Object.entries(byProvider).map(([provider, ids]) =>
			fetchCardDetails(ids, provider).then(details => ({ provider, details }))
		)
	);

	const allDetails: Record<string, MtgCard | RiftboundCard | PokemonCard | PluginResultCard> = {};
	for (const { details } of detailMaps) {
		Object.assign(allDetails, details);
	}

	// Same reasoning as `enrichEntries`: a row from a plugin that's since been disabled can't be
	// hydrated, and a nameless row is worse than no row.
	return entries
		.filter(entry => {
			const p = entry.provider || 'MagicSQLite';
			return !(p.startsWith('plugin-') && allDetails[entry.id] === undefined);
		})
		// Annotated rather than cast, so a field left out here is a type error rather than an
		// undefined the deck view turns into NaN
		.map((entry): DeckCard => ({
			...(allDetails[entry.id] ?? {}),
			id: entry.id,
			finish: entry.finish ?? '',
			board: entry.board ?? '',
			quantity: entry.quantity,
			wantQuantity: entry.wantQuantity,
			provider: entry.provider || 'MagicSQLite',
			timeAdded: entry.timeAdded,
			timeUpdated: entry.timeUpdated
		}));
}

export async function getCollectionCards(
	collection: string,
	page: number,
	sortBy = '',
	sortOrder = 'Asc',
	provider = ''
): Promise<CollectionCard[]> {
	const entries = await getRawCollectionEntries(collection, page, sortBy, sortOrder, provider);
	return enrichEntries(entries);
}

export async function getCollectionCount(collection: string, provider = ''): Promise<number> {
	const key = `stats:${collection}:count:${provider}`;
	return cachedStats(key, () => {
		const params = new URLSearchParams();
		if (provider) params.set('provider', provider);
		return fetchJSON(`/api/collection/cards/${encodeURIComponent(collection)}/count?${params}`);
	});
}

// Shareable, read-only collection view — a single request returns a page of
// fully merged card data (entry + card details), unlike getCollectionCards
// which needs a follow-up batch lookup per provider. Lives under /api/share
// so a reverse proxy can expose just this prefix (plus the /share webui2
// route) without authenticating the rest of the app. Reachable only via an
// opaque share token the owner explicitly created — the collection name
// alone grants no access.
export interface PublicCollectionPage {
	cards: CollectionCard[];
	total: number;
}

export async function getPublicCollectionCards(
	token: string,
	page: number,
	sortBy = '',
	sortOrder = 'Asc'
): Promise<PublicCollectionPage> {
	const params = new URLSearchParams({
		offset: String((page - 1) * PAGE_SIZE),
		limit: String(PAGE_SIZE)
	});
	if (sortBy) params.set('sort_by', sortBy);
	if (sortOrder !== 'Asc') params.set('sort_order', sortOrder);
	return fetchJSON(`/api/share/${encodeURIComponent(token)}?${params}`);
}

// Share link management — owner-only, lives under /api/collection so it's
// never exposed by a proxy exception scoped to /api/share.
export interface ShareLink {
	token: string;
	collectionId: string;
	createdAt: string;
}

export async function listShareLinks(collection: string): Promise<ShareLink[]> {
	return fetchJSON(`/api/collection/share/${encodeURIComponent(collection)}`);
}

export async function createShareLink(collection: string): Promise<ShareLink> {
	return fetchJSON(`/api/collection/share/${encodeURIComponent(collection)}`, {
		method: 'POST'
	});
}

export async function revokeShareLink(collection: string, token: string): Promise<void> {
	await fetchJSON(`/api/collection/share/${encodeURIComponent(collection)}/${encodeURIComponent(token)}`, {
		method: 'DELETE'
	});
}

export async function searchCollectionCards(
	collection: string,
	filters: SearchFilters,
	page: number
): Promise<CollectionCard[]> {
	const entries = await getRawSearchEntries(collection, filters, page);
	return enrichEntries(entries);
}

export async function searchCollectionCount(
	collection: string,
	filters: SearchFilters
): Promise<number> {
	const params = new URLSearchParams();
	if (filters.provider) params.set('provider', filters.provider);
	return fetchJSON(`/api/collection/cards/${encodeURIComponent(collection)}/search/count?${params}`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify(buildSearchBody(filters))
	});
}

type CardToAdd = PartialBy<components['schemas']['CardToAdd'], 'purchasePrice' | 'purchaseCurrency' | 'provider' | 'finish'>;

// A search result's `activeSystem` tab value is either a real system's
// provider name as-is (e.g. "RiftboundSQLite"), or `plugin:{name}` — the
// colon is just this UI's internal sentinel for "show the plugin filter
// fields," and needs translating to the `plugin-{name}` (dash) convention
// the server actually stores/expects as a provider string. The provider is
// always lowercase even when the plugin is configured as e.g. "Books" (which
// is still what's displayed).
export function providerFromActiveSystem(activeSystem: string): string {
	return activeSystem.startsWith('plugin:')
		? pluginProvider(activeSystem.slice('plugin:'.length))
		: activeSystem;
}

function pluginProvider(name: string): string {
	return `plugin-${name.toLowerCase()}`;
}

export async function addCardToCollection(
	collection: string,
	cardId: string,
	finish = '',
	quantity = 1,
	purchase?: { value: number; currency: string } | null,
	provider?: string
): Promise<void> {
	const body: CardToAdd = {
		id: cardId,
		finish,
		quantity,
		...(purchase ? { purchasePrice: purchase.value, purchaseCurrency: purchase.currency } : {}),
		...(provider ? { provider } : {})
	};
	await fetchJSON(`/api/collection/cards/${encodeURIComponent(collection)}/add`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify(body)
	});
	invalidateCollectionStats(collection);
}

export async function deleteCardFromCollection(collection: string, cardId: string, finish: string, quantity: number): Promise<void> {
	await fetchJSON(`/api/collection/cards/${encodeURIComponent(collection)}/delete`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify({ id: cardId, finish, quantity })
	});
	invalidateCollectionStats(collection);
}

export async function adjustWantQuantity(collection: string, cardId: string, delta: number, provider?: string): Promise<void> {
	await fetchJSON(`/api/collection/cards/${encodeURIComponent(collection)}/want`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify({ id: cardId, delta, ...(provider ? { provider } : {}) })
	});
	invalidateCollectionStats(collection);
}

type MoveCardRequest = PartialBy<components['schemas']['CollectionCard'], 'provider' | 'timeAdded' | 'wantQuantity'>;

export async function moveCards(
	toCollection: string,
	cards: MoveCardRequest[]
): Promise<void> {
	await fetchJSON(`/api/collection/move/${encodeURIComponent(toCollection)}`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify(cards)
	});
}

export type CsvField = components['schemas']['CsvField'];
export type CsvColumn = components['schemas']['CsvColumn'];
export type CsvLayout = components['schemas']['CsvLayout'];
export type CsvLayoutsInfo = components['schemas']['CsvLayoutsInfo'];
export type CsvFieldInfo = components['schemas']['CsvFieldInfo'];
export type CsvPreset = components['schemas']['CsvPreset'];

/** The fields CSV import/export understands, and the built-in layouts. */
export async function getCsvLayouts(): Promise<CsvLayoutsInfo> {
	return cachedFetch('csv_layouts', () => fetchJSON<CsvLayoutsInfo>('/api/collection/csv_layouts'));
}

/**
 * Imports a CSV file as `collection`. `layout` says which of the file's
 * columns holds which field; without it the server expects gathers' own
 * column names.
 */
export async function importCards(collection: string, file: File, layout?: CsvLayout): Promise<void> {
	const form = new FormData();
	form.append('file', file);
	form.append('collection', collection);
	if (layout) form.append('layout', JSON.stringify(layout));
	await fetchJSON<null>('/api/collection/import', { method: 'POST', body: form });
}

/** The collection as CSV with exactly `layout`'s columns. */
export async function exportCollection(collection: string, layout: CsvLayout): Promise<Blob> {
	const res = await fetch(`/api/collection/export/${encodeURIComponent(collection)}`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify(layout)
	});
	if (!res.ok) {
		const body = await res.json().catch(() => null) as { error?: string } | null;
		throw new Error(body?.error ?? `${res.status} ${res.statusText}`);
	}
	return res.blob();
}

export async function getCollectionValue(collection: string): Promise<ValueBreakdown | null> {
	return cachedStats(`stats:${collection}:value`, () =>
		fetchJSON<ValueBreakdown>(`/api/collection/cards/${encodeURIComponent(collection)}/value_breakdown`).catch(() => null)
	);
}

export type CollectionValueHistory = components['schemas']['CollectionValueHistory'];
export type CollectionValueCards = components['schemas']['CollectionValueCards'];
export type ValueCardEntry = components['schemas']['ValueCardEntry'];

/** What the cards now in `collection` were worth on each recorded day. */
export async function getCollectionValueHistory(collection: string): Promise<CollectionValueHistory | null> {
	return cachedStats(`stats:${collection}:value_history`, () =>
		fetchJSON<CollectionValueHistory>(`/api/collection/cards/${encodeURIComponent(collection)}/value_history`).catch(() => null)
	);
}

/** Every owned, priced entry of `collection`, with its price `days` ago. */
export async function getCollectionValueCards(collection: string, days: number): Promise<CollectionValueCards | null> {
	return cachedStats(`stats:${collection}:value_cards:${days}`, () =>
		fetchJSON<CollectionValueCards>(`/api/collection/cards/${encodeURIComponent(collection)}/value_cards?days=${days}`).catch(() => null)
	);
}

// MTG search
export async function searchMtg(filters: SearchFilters, page: number): Promise<MtgCard[]> {
	return fetchJSON(`/api/mtg/cards/search?limit=${PAGE_SIZE}&skip=${(page - 1) * PAGE_SIZE}`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify(buildSearchBody(filters))
	});
}

export async function searchRiftbound(filters: SearchFilters, page: number): Promise<RiftboundCard[]> {
	return fetchJSON(`/api/riftbound/cards/search?limit=${PAGE_SIZE}&skip=${(page - 1) * PAGE_SIZE}`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify(buildSearchBody(filters))
	});
}

export async function searchPokemon(filters: SearchFilters, page: number): Promise<PokemonCard[]> {
	return fetchJSON(`/api/pokemon/cards/search?limit=${PAGE_SIZE}&skip=${(page - 1) * PAGE_SIZE}`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify(buildSearchBody(filters))
	});
}

// A plugin-sourced card's `provider` is stored/returned by the server as
// lowercase `plugin-{name}` (see `cards_add` in collections.rs) — matched here so a
// search result and the same card once added to a collection carry the
// same provider string.
function mapPluginCard(name: string, c: PluginCardWire): PluginResultCard {
	return {
		id: c.id,
		name: c.name,
		setCode: c.set_code || undefined,
		setName: c.set_name || undefined,
		collectorNumber: c.collector_number || undefined,
		description: c.description ?? undefined,
		image: c.image_url ?? undefined,
		extra: c.extra && Object.keys(c.extra).length > 0 ? c.extra : undefined,
		provider: pluginProvider(name)
	};
}

// Plugin search — the wire contract (retrieval::systems::plugin) only knows
// `text`/`set_code`, nothing like mana cost or rarity, so most of `filters`
// is intentionally left unmapped.
export async function searchPlugin(name: string, filters: SearchFilters, page: number): Promise<PluginResultCard[]> {
	const raw: PluginCardWire[] = await fetchJSON(`/api/plugins/${encodeURIComponent(name)}/search`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify({
			filters: {
				text: filters.name || filters.text || null,
				set_code: filters.setCode || null
			},
			skip: (page - 1) * PAGE_SIZE,
			limit: PAGE_SIZE
		})
	});
	return raw.map(c => mapPluginCard(name, c));
}

export async function getRandomMtgCard(): Promise<MtgCard> {
	return fetchJSON('/api/mtg/cards/random');
}

export async function getRandomRiftboundCard(): Promise<RiftboundCard> {
	return fetchJSON('/api/riftbound/cards/random');
}

export async function getRandomPokemonCard(): Promise<PokemonCard> {
	return fetchJSON('/api/pokemon/cards/random');
}

/** A game's sets, card types and grouping modes — what its search form offers. */
export async function getSystemMeta(game: GameKey): Promise<SystemMeta> {
	return cachedFetch(`${game}-meta`, () => fetchJSON<SystemMeta>(`/api/${game}/meta`));
}

async function fetchPrices(endpoint: string, ids: string[]): Promise<Record<string, CardPrices>> {
	const missing = ids.filter(id => !priceCache.has(id));
	if (missing.length) {
		const params = missing.map(id => `ids=${encodeURIComponent(id)}`).join('&');
		const result = await fetchJSON<Record<string, CardPrices>>(`${endpoint}?${params}`).catch(() => ({} as Record<string, CardPrices>));
		for (const [id, prices] of Object.entries(result)) priceCache.set(id, prices);
	}
	return Object.fromEntries(ids.flatMap(id => priceCache.has(id) ? [[id, priceCache.get(id)!]] : []));
}

export async function getMtgPrices(ids: string[]): Promise<Record<string, CardPrices>> {
	if (!ids.length) return {};
	return fetchPrices('/api/mtg/prices', ids);
}

export async function getPokemonPrices(ids: string[]): Promise<Record<string, CardPrices>> {
	if (!ids.length) return {};
	return fetchPrices('/api/pokemon/prices', ids);
}

export async function getRiftboundPrices(ids: string[]): Promise<Record<string, CardPrices>> {
	if (!ids.length) return {};
	return fetchPrices('/api/riftbound/prices', ids);
}

// Price fetcher for a provider / active system, or null when it has no
// prices (plugins).
export function pricesFetcher(provider: string): ((ids: string[]) => Promise<Record<string, CardPrices>>) | null {
	return provider === 'MagicSQLite' || provider === 'Scryfall' ? getMtgPrices
		: provider === 'PokemonSQLite' ? getPokemonPrices
		: provider === 'RiftboundSQLite' ? getRiftboundPrices
		: null;
}

// Current market prices of one card from whichever system holds it, or null
// when that system has none (plugins) or pricing is off.
export async function getCardPrices(provider: string, id: string): Promise<CardPrices | null> {
	const fetcher = pricesFetcher(provider);
	if (!fetcher) return null;
	return (await fetcher([id]))[id] ?? null;
}

// Price history — daily prices the server records for cards tracked in
// collections, when `price_history_enabled`. Recorded at most daily, so a
// session-long cache is plenty.
export type PriceHistoryEntry = components['schemas']['PriceHistoryEntry'];
const priceHistoryCache: Map<string, Promise<PriceHistoryEntry[]>> = new Map();

/** A card's recorded prices, oldest first; empty when there are none, price
 *  history is off, or the request fails. */
export function getPriceHistory(provider: string, id: string): Promise<PriceHistoryEntry[]> {
	const key = `${provider}:${id}`;
	let entries = priceHistoryCache.get(key);
	if (!entries) {
		entries = fetchJSON<{ enabled: boolean; entries: PriceHistoryEntry[] }>(
			`/api/collection/price_history/${encodeURIComponent(provider)}/${encodeURIComponent(id)}`
		)
			.then(r => (r.enabled ? r.entries : []))
			.catch(() => {
				priceHistoryCache.delete(key);
				return [];
			});
		priceHistoryCache.set(key, entries);
	}
	return entries;
}

// Purchase history
export type PurchaseEntry = components['schemas']['CollectionPurchaseHistoryEntry'];
type PurchaseHistoryEntry = components['schemas']['PurchaseHistoryEntry'];

export async function getAllPurchaseHistory(collection: string): Promise<PurchaseEntry[]> {
	const data = await fetchJSON<{ entries: PurchaseEntry[] }>(
		`/api/collection/cards/${encodeURIComponent(collection)}/purchase_history`
	).catch(() => ({ entries: [] }));
	return data.entries;
}

export async function deletePurchaseEntry(collection: string, entryId: number): Promise<void> {
	await fetchJSON(
		`/api/collection/cards/${encodeURIComponent(collection)}/purchase_history_entry/${entryId}`,
		{ method: 'DELETE' }
	);
	invalidatePurchaseHistory(collection);
}

export async function updatePurchaseEntry(
	collection: string,
	entryId: number,
	quantity: number,
	price_per_unit: number | null,
	currency?: string
): Promise<void> {
	await fetchJSON(`/api/collection/cards/${encodeURIComponent(collection)}/purchase_history_entry/${entryId}`, {
		method: 'PATCH',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify({ quantity, price_per_unit, ...(currency ? { currency } : {}) })
	});
	invalidatePurchaseHistory(collection);
}

export async function getPurchaseHistory(collection: string, cardId: string): Promise<PurchaseHistoryEntry[]> {
	const key = `${collection}:${cardId}`;
	if (purchaseHistoryCache.has(key)) return purchaseHistoryCache.get(key)!;
	const data = await fetchJSON<{ entries: PurchaseHistoryEntry[] }>(
		`/api/collection/cards/${encodeURIComponent(collection)}/purchase_history/${encodeURIComponent(cardId)}`
	).catch(() => ({ entries: [] }));
	purchaseHistoryCache.set(key, data.entries);
	return data.entries;
}

// Settings
export async function getSettings(): Promise<Settings> {
	return fetchJSON('/api/settings');
}

// Settings that environment variables override at startup, so editing them
// here doesn't take effect while the variable is set.
export async function getEnvOverrides(): Promise<EnvOverride[]> {
	return fetchJSON('/api/settings/env_overrides');
}

// Every retailer the active systems' price sources can list cards under —
// what `price_source_priority` can rank.
export async function getPriceSources(): Promise<PriceSourceOption[]> {
	return fetchJSON('/api/settings/price_sources');
}

export async function saveSettings(settings: Settings): Promise<Settings> {
	return fetchJSON('/api/settings', {
		method: 'POST',
		headers: { 'Content-Type': 'application/json' },
		body: JSON.stringify(settings)
	});
}

// Restarts the server in place, then waits for it to answer again. The old
// process stops accepting connections as soon as it's asked to restart, so a
// short pause before polling can't be mistaken for the old server still being up.
export async function restartServer(timeoutMs = 60_000): Promise<void> {
	await fetchJSON('/api/settings/restart', { method: 'POST' });
	invalidateSystemInfo();
	const deadline = Date.now() + timeoutMs;
	await new Promise(resolve => setTimeout(resolve, 1000));
	while (Date.now() < deadline) {
		try {
			if ((await fetch('/api/system')).ok) return;
		} catch {
			/* still down */
		}
		await new Promise(resolve => setTimeout(resolve, 1000));
	}
	throw new Error('Server did not come back after restarting');
}

/** Downloads a zip of every collection (and price history, when kept). */
export const BACKUP_URL = '/api/settings/backup';

/**
 * Replaces all collections (and price history, when the backup has it) with
 * an uploaded backup zip. Returns whether price history was replaced too.
 */
export async function restoreBackup(file: File): Promise<{ priceHistoryRestored: boolean }> {
	const form = new FormData();
	form.append('file', file);
	const result = await fetchJSON<{ price_history_restored: boolean }>(BACKUP_URL, { method: 'POST', body: form });
	// Everything cached may describe data that no longer exists.
	invalidateCache();
	invalidateCollectionStats();
	purchaseHistoryCache.clear();
	return { priceHistoryRestored: result.price_history_restored };
}

export async function triggerUpdate(endpoint: string): Promise<string> {
	const result = await fetchJSON<string | boolean>(endpoint, { method: 'POST' });
	return typeof result === 'string' ? result : 'Done';
}

type ApiSearchFilters = components['schemas']['APICardSearchFilters'];

function buildSearchBody(filters: SearchFilters): Partial<ApiSearchFilters> {
	const body: Partial<ApiSearchFilters> = {};
	if (filters.name) body.name = filters.name;
	if (filters.setCode) body.set_code = filters.setCode;
	if (filters.rarity) body.rarity = filters.rarity as ApiSearchFilters['rarity'];
	if (filters.artist) body.artist = filters.artist;
	if (filters.text) body.text = filters.text;
	if (filters.collectorNumber) body.collector_number = filters.collectorNumber;
	if (filters.colorIdentities.length) body.color_identities = filters.colorIdentities as ApiSearchFilters['color_identities'];
	if (filters.domains.length) body.domains = filters.domains as ApiSearchFilters['domains'];
	if (filters.energyTypes.length) body.energy_types = filters.energyTypes as ApiSearchFilters['energy_types'];
	if (filters.cardTypes.length) body.any_types = filters.cardTypes;
	if (filters.finishes.length) body.finishes = filters.finishes;
	const pokedex = parseInt(filters.pokedex, 10);
	if (!isNaN(pokedex)) body.pokedex = pokedex;
	if (filters.sortBy) body.sort_by = filters.sortBy as ApiSearchFilters['sort_by'];
	if (filters.sortOrder) body.sort_order = filters.sortOrder as ApiSearchFilters['sort_order'];
	if (filters.unique) body.unique = filters.unique;

	// MTG-only advanced filters
	const manaMin = parseFloat(filters.manaValueMin);
	if (!isNaN(manaMin)) body.mana_value_min = manaMin;
	const manaMax = parseFloat(filters.manaValueMax);
	if (!isNaN(manaMax)) body.mana_value_max = manaMax;
	if (filters.colors.length) body.colors = filters.colors as ApiSearchFilters['colors'];
	const keywords = filters.keywords.split(',').map(k => k.trim()).filter(Boolean);
	if (keywords.length) body.keywords = keywords;
	if (filters.power) body.power = filters.power;
	if (filters.toughness) body.toughness = filters.toughness;
	if (filters.loyalty) body.loyalty = filters.loyalty;
	if (filters.defense) body.defense = filters.defense;
	if (filters.isReserved) body.is_reserved = filters.isReserved === 'true';
	if (filters.isPromo) body.is_promo = filters.isPromo === 'true';
	if (filters.isReprint) body.is_reprint = filters.isReprint === 'true';
	if (filters.isFullArt) body.is_full_art = filters.isFullArt === 'true';
	if (filters.borderColor) body.border_color = filters.borderColor;
	if (filters.legalIn) body.legal_in = filters.legalIn;
	return body;
}

export { PAGE_SIZE };
