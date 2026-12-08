<script lang="ts">
	import type { AnyCard, CollectionCard, CardGroup, DeckCard, MtgCard, RiftboundCard, PokemonCard } from '$lib/types';
	import { cardImageUrl, rarityClass, finishLabel, catalogFinishes } from '$lib/types';
	import { cachedImageUrl, syncCachedImageUrl } from '$lib/imageCache';
	import { app } from '$lib/state.svelte';
	import { getCardPrices } from '$lib/api';
	import { finishPrice, formatMoney, preferredRetailerName } from '$lib/currency.svelte';
	import { retailerLabel } from '$lib/format';
	import type { CardPrices } from '$lib/types';
	import MtgCardDetail from './MtgCardDetail.svelte';
	import PriceHistoryChart from './PriceHistoryChart.svelte';
	import RiftboundCardDetail from './RiftboundCardDetail.svelte';
	import PokemonCardDetail from './PokemonCardDetail.svelte';
	import FinishList from './FinishList.svelte';
	import type { Money } from '$lib/currency.svelte';

	interface Props {
		card: AnyCard | CollectionCard | CardGroup | DeckCard;
		onclose: () => void;
		onWantChange?: (delta: number) => void;
		/** Collection view only: change the owned quantity of one finish. */
		onAdjust?: (finish: string, delta: number, purchase?: Money | null) => void;
		/** Deck view only: change the row's Have (`quantity`) or Want count. */
		onDeckAdjust?: (delta: number, field: 'quantity' | 'wantQuantity') => void;
		/** The deck's boards, for moving this row; with `onDeckMove`. */
		deckBoards?: string[];
		/** Moves the whole row (Have and Want) to another board. */
		onDeckMove?: (toBoard: string) => void;
	}

	let { card, onclose, onWantChange, onAdjust, onDeckAdjust, deckBoards = [], onDeckMove }: Props = $props();
	const deckRow = $derived(card as DeckCard);

	const wantQty = $derived((card as CollectionCard).wantQuantity ?? 0);
	// Only present when opened from the collection view (a CardGroup) —
	// a search-result card has no owned finishes to list.
	const ownedFinishes = $derived((card as CardGroup).entries?.filter(e => (e.quantity ?? 0) > 0) ?? []);

	// The one finish a single row stands for (a deck row's foil copy, say), when there are no
	// grouped entries to say which are owned. Search results carry none.
	const ownFinish = $derived((card as CardGroup).entries ? undefined : (card as { finish?: string }).finish);

	// Catalog finishes this card is actually printed in (MTG, Pokemon — see
	// `CollectionCard.finishes`). Only worth a row when there's a real choice.
	const printedFinishes = $derived(catalogFinishes(card as { finishes?: string[] }));

	// Duck-type the system from whichever fields are present — cards from search
	// results and from a collection listing (which merges card detail + entry
	// fields) share the same shapes.
	const mtg = $derived(card as MtgCard & CollectionCard);
	const rift = $derived(card as RiftboundCard & CollectionCard);
	const poke = $derived(card as PokemonCard & CollectionCard);
	const isMtg = $derived('colorIdentity' in card);
	const isRift = $derived('domains' in card);
	const isPoke = $derived('energyTypes' in card && !isMtg);
	// A plugin card (or anything else not shaped like one of the three known
	// systems) has none of the fields those branches key on — show just the
	// name and image rather than a "Set"/"Collector #" row that's either
	// blank or, worse, shows a value the fallback happened to duck-type its
	// way into (e.g. a plugin's own `collectorNumber` meaning isn't a real
	// collector number — see https://codeberg.org/morosanmihail/gathers/wiki/Plugins).
	const isKnownSystem = $derived(isMtg || isRift || isPoke);

	// A plugin card's freeform `extra` fields (e.g. a book's "author"), shown
	// as label/value rows, sorted by key.
	const extraFields = $derived(
		Object.entries((card as CollectionCard).extra ?? {})
			.filter(([, value]) => value !== '')
			.sort(([a], [b]) => a.localeCompare(b))
	);

	const setName = $derived(
		mtg.setName ||
		(card.setCode ? app.cardSets.find(s => s.code.toLowerCase() === card.setCode!.toLowerCase())?.name : '') ||
		(isPoke ? card.setCode : '') ||
		''
	);

	// Pokemon's `setCode` field actually holds the full set name (e.g. "Paradox
	// Rift") — the short form key printed in the card's corner (e.g. "PAR")
	// lives in `setShortCode` instead.
	const setDisplayCode = $derived(isPoke ? poke.setShortCode : card.setCode);

	// The system holding this card, as collections store it (see the server's
	// `NamedRetrievalSystem::name`). A collection entry says; a search result
	// only tells us by shape.
	const provider = $derived(
		(card as CollectionCard).provider
		|| (isMtg ? app.systems.find(s => s === 'MagicSQLite' || s === 'Scryfall') ?? ''
			: isPoke ? 'PokemonSQLite'
			: isRift ? 'RiftboundSQLite'
			: '')
	);

	let currentPrices = $state<CardPrices | null>(null);
	// Keyed on the id rather than `card` itself, so an updated copy of the
	// same card (after a quantity edit) doesn't refetch and blank the prices.
	const cardId = $derived(card.id);
	$effect(() => {
		const prov = provider, id = cardId;
		currentPrices = null;
		if (!app.pricingEnabled || !prov) return;
		getCardPrices(prov, id).then(p => {
			if (prov === provider && id === cardId) currentPrices = p;
		});
	});

	// Current price of each finish worth showing: the ones owned (collection
	// view), else the row's own (deck view), else the ones it's printed in,
	// else just the default.
	const priceFinishes = $derived(
		ownedFinishes.length ? ownedFinishes.map(e => e.finish ?? '')
		: ownFinish !== undefined ? [ownFinish]
		: printedFinishes.length ? printedFinishes
		: ['']
	);
	const currentPriceRows = $derived(
		[...new Set(priceFinishes)].flatMap(f => {
			const p = finishPrice(currentPrices ?? undefined, f);
			return p ? [{ finish: f, text: formatMoney(p.value, p.currency) }] : [];
		})
	);
	const priceSource = $derived(currentPrices ? preferredRetailerName(currentPrices) : undefined);

	const rawImgUrl = $derived(cardImageUrl(card as Parameters<typeof cardImageUrl>[0]));
	let imgUrl = $state('');
	$effect(() => {
		const raw = rawImgUrl;
		if (!raw) { imgUrl = ''; return; }
		const cached = syncCachedImageUrl(raw);
		imgUrl = cached || '';
		cachedImageUrl(raw).then(u => { if (imgUrl !== u) imgUrl = u; });
	});

	let imgExpanded = $state(false);
	function toggleImgExpanded() {
		imgExpanded = !imgExpanded;
	}
</script>

<div
	class="modal-overlay"
	onclick={(e) => e.target === e.currentTarget && onclose()}
	onkeydown={(e) => e.key === 'Escape' && (imgExpanded ? (imgExpanded = false) : onclose())}
	role="dialog"
	aria-modal="true"
	tabindex="-1"
>
	<div class="modal card-detail-modal">
		<div class="modal-header">
			<h3>{card.name}</h3>
			<button class="btn btn-ghost btn-icon" onclick={onclose} title="Close">✕</button>
		</div>

		<div class="modal-body">
			<div class="card-detail-body">
				<div class="card-detail-art">
					{#if imgUrl}
						{#if imgExpanded}
							<button class="img-expand-backdrop" onclick={toggleImgExpanded} aria-label="Shrink image"></button>
						{/if}
						<button
							class="card-detail-img-btn"
							class:expanded={imgExpanded}
							onclick={toggleImgExpanded}
							title={imgExpanded ? 'Click to shrink' : 'Click to enlarge'}
							aria-label={imgExpanded ? 'Shrink card image' : 'Enlarge card image'}
						>
							<img src={imgUrl} alt={card.name} />
						</button>
					{:else}
						<div class="card-detail-art-placeholder">
							<div style="font-size: 2.5rem;">🃏</div>
							<div>No image available</div>
						</div>
					{/if}
				</div>

				<div class="card-detail-info">
					<!-- Common meta — only meaningful for a recognized system; a
					     plugin card's fallback is just the name (see isKnownSystem). -->
					{#if isKnownSystem}
						<div class="card-detail-row">
							<span class="card-detail-label">Set</span>
							<span>{setName || '—'} {setDisplayCode ? `(${setDisplayCode.toUpperCase()})` : ''}</span>
						</div>
						<div class="card-detail-row">
							<span class="card-detail-label">Collector #</span>
							<span>{card.collectorNumber ?? '—'}</span>
						</div>
					{/if}
					{#if card.rarity}
						<div class="card-detail-row">
							<span class="card-detail-label">Rarity</span>
							<span class={rarityClass(card.rarity)}>{card.rarity}</span>
						</div>
					{/if}
					{#each extraFields as [key, value] (key)}
						<div class="card-detail-row">
							<span class="card-detail-label">{key.replace(/[_-]+/g, ' ')}</span>
							<span>{value}</span>
						</div>
					{/each}
					{#if printedFinishes.length > 1}
						<div class="card-detail-row">
							<span class="card-detail-label">Finishes</span>
							<span>{printedFinishes.map((f) => finishLabel(f, card)).join(', ')}</span>
						</div>
					{/if}
					{#if currentPriceRows.length > 0}
						<div class="card-detail-row">
							<span class="card-detail-label">Price</span>
							<span>
								{#each currentPriceRows as row, i (row.finish)}
									{i > 0 ? ' · ' : ''}{#if currentPriceRows.length > 1}<span class="price-finish">{finishLabel(row.finish, card)}</span>{' '}{/if}<strong>{row.text}</strong>
								{/each}
								{#if priceSource}<span class="price-source">at {retailerLabel(priceSource)}</span>{/if}
							</span>
						</div>
					{/if}
					{#if onDeckAdjust}
						{#if deckRow.finish}
							<div class="card-detail-row">
								<span class="card-detail-label">Finish</span>
								<span>{finishLabel(deckRow.finish, card)}</span>
							</div>
						{/if}
						<div class="card-detail-row">
							<span class="card-detail-label" title="Copies this deck has to hand">Have</span>
							<span class="qty-row">
								<button class="qty-btn" disabled={(deckRow.quantity ?? 0) <= 0} onclick={() => onDeckAdjust(-1, 'quantity')}>−</button>
								<span class="qty-val">{deckRow.quantity ?? 0}</span>
								<button class="qty-btn add" onclick={() => onDeckAdjust(1, 'quantity')}>+</button>
							</span>
						</div>
						<div class="card-detail-row">
							<span class="card-detail-label" title="Copies this deck calls for">Want</span>
							<span class="qty-row">
								<button class="qty-btn" disabled={(deckRow.wantQuantity ?? 0) <= 0} onclick={() => onDeckAdjust(-1, 'wantQuantity')}>−</button>
								<span class="qty-val">{deckRow.wantQuantity ?? 0}</span>
								<button class="qty-btn add" onclick={() => onDeckAdjust(1, 'wantQuantity')}>+</button>
							</span>
						</div>
						{#if onDeckMove && deckBoards.length > 1}
							<div class="card-detail-row">
								<span class="card-detail-label" title="Moves every copy, had and wanted, to another board">Board</span>
								<select
									class="select deck-detail-board"
									value={deckRow.board ?? ''}
									disabled={(deckRow.quantity ?? 0) <= 0 && (deckRow.wantQuantity ?? 0) <= 0}
									onchange={(e) => {
										const target = e.currentTarget.value;
										// Snap back until the move lands; the new board arrives with the reload
										e.currentTarget.value = deckRow.board ?? '';
										if (target !== (deckRow.board ?? '')) onDeckMove(target);
									}}
								>
									{#each deckBoards as b (b)}
										<option value={b}>{b}</option>
									{/each}
								</select>
							</div>
						{/if}
					{/if}
					{#if (card as CardGroup).entries}
						{#if onAdjust}
							<div class="card-detail-row">
								<span class="card-detail-label">Owned</span>
								<div class="owned-editor">
									<FinishList
										group={card as CardGroup}
										cardPrices={currentPrices ?? undefined}
										{onAdjust}
									/>
								</div>
							</div>
						{:else if ownedFinishes.length > 0}
							<div class="card-detail-row">
								<span class="card-detail-label">Owned</span>
								<span>
									{#each ownedFinishes as entry, i (entry.finish ?? '')}
										{i > 0 ? ', ' : ''}{entry.quantity} {finishLabel(entry.finish ?? '', card)}
									{/each}
								</span>
							</div>
						{/if}
						{#if onWantChange}
							<div class="card-detail-row">
								<span class="card-detail-label">Want</span>
								<span style="display:flex; align-items:center; gap:6px;">
									<button class="qty-btn" disabled={wantQty <= 0} onclick={() => onWantChange?.(-1)}>−</button>
									<span class="qty-val">{wantQty}</span>
									<button class="qty-btn add" onclick={() => onWantChange?.(1)}>+</button>
								</span>
							</div>
						{/if}
					{/if}

					{#if isMtg}
						<MtgCardDetail card={mtg} />
					{:else if isRift}
						<RiftboundCardDetail card={rift} />
					{:else if isPoke}
						<PokemonCardDetail card={poke} />
					{/if}
				</div>
			</div>

			<PriceHistoryChart
				{provider}
				cardId={card.id}
				initialFinish={ownedFinishes[0]?.finish ?? ownFinish ?? ''}
				{currentPrices}
				{card}
			/>
		</div>
	</div>
</div>

<style>
	.card-detail-modal { max-width: 820px; }

	.card-detail-body {
		display: grid;
		grid-template-columns: 240px 1fr;
		gap: 20px;
		align-items: start;
	}

	@media (max-width: 620px) {
		.card-detail-body { grid-template-columns: 1fr; }
	}

	.card-detail-art img {
		width: 100%;
		border-radius: var(--radius-lg);
		display: block;
	}

	.card-detail-img-btn {
		display: block;
		width: 100%;
		padding: 0;
		border: none;
		background: none;
		cursor: zoom-in;
	}

	.card-detail-img-btn img {
		border-radius: var(--radius-lg);
	}

	.card-detail-img-btn.expanded {
		position: fixed;
		top: 50%;
		left: 50%;
		transform: translate(-50%, -50%);
		width: auto;
		height: 92vh;
		max-width: 92vw;
		z-index: 310;
		cursor: zoom-out;
	}

	.card-detail-img-btn.expanded img {
		height: 100%;
		width: auto;
		max-width: 92vw;
		box-shadow: 0 10px 40px rgba(0, 0, 0, 0.5);
	}

	.img-expand-backdrop {
		position: fixed;
		inset: 0;
		background: rgba(0, 0, 0, 0.7);
		border: none;
		padding: 0;
		z-index: 300;
		cursor: zoom-out;
	}

	.card-detail-art-placeholder {
		width: 100%;
		aspect-ratio: 5 / 7;
		border-radius: var(--radius-lg);
		background: var(--surface2);
		color: var(--text2);
		display: flex;
		flex-direction: column;
		align-items: center;
		justify-content: center;
		gap: 8px;
		font-size: 0.82rem;
		text-align: center;
	}

	.card-detail-info {
		display: flex;
		flex-direction: column;
		gap: 10px;
		min-width: 0;
	}

	.card-detail-row {
		display: flex;
		gap: 8px;
		align-items: baseline;
		font-size: 0.88rem;
	}

	.owned-editor {
		min-width: 0;
		align-self: center;
	}

	.price-finish {
		color: var(--text2);
	}

	.price-source {
		margin-left: 6px;
		color: var(--text3);
		font-size: 0.78rem;
	}

	.card-detail-label {
		flex-shrink: 0;
		width: 110px;
		color: var(--text2);
		font-size: 0.72rem;
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.06em;
	}

</style>
