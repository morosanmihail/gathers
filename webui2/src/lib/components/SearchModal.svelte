<script lang="ts">
	import SearchPanel from './SearchPanel.svelte';
	import CardResultsList from './CardResultsList.svelte';
	import CardDetailModal from './CardDetailModal.svelte';
	import { searchMtg, searchRiftbound, searchPokemon, searchPlugin, addCardToCollection, adjustDeckCard, adjustWantQuantity, providerFromActiveSystem, pricesFetcher, PAGE_SIZE } from '$lib/api';
	import { app } from '$lib/state.svelte';
	import { defaultFilters, finishLabel } from '$lib/types';
	import type { AnyCard, CollectionCard, CardPrices, ViewMode } from '$lib/types';
	import { currencySymbol, preferredCurrency } from '$lib/currency.svelte';

	interface Props {
		collection: string;
		/** Set when the target is a deck: which board an added card lands on.
		 *  Switches adds to the deck endpoint and hides the wantlist action.
		 *  A deck does have wanted copies, but they belong to a board, which
		 *  is set on the deck page rather than guessed at from here. */
		deckBoard?: string | null;
		onclose: () => void;
		onAdded?: () => void;
	}

	let { collection, deckBoard = null, onclose, onAdded }: Props = $props();

	let filters = $state(defaultFilters());
	let results = $state<AnyCard[]>([]);
	let loading = $state(false);
	let page = $state(1);
	let total = $state(0);
	let searched = $state(false);
	let searchError = $state('');
	let toast = $state('');
	let addPrice = $state('');
	let activeSystem = $state('');
	let viewMode = $state<ViewMode>('grid');
	let prices = $state<Record<string, CardPrices>>({});
	let detailCard = $state<AnyCard | null>(null);
	let resultsPane = $state<HTMLElement | null>(null);

	$effect(() => {
		if (!activeSystem && app.systems.length > 0) activeSystem = app.systems[0];
	});

	function handleSystemChange(sys: string) {
		activeSystem = sys;
		results = [];
		prices = {};
		searched = false;
		filters = defaultFilters();
	}

	async function doSearch(p = 1) {
		loading = true;
		searchError = '';
		page = p;
		try {
			let data: AnyCard[];
			if (activeSystem.startsWith('plugin:')) {
				data = await searchPlugin(activeSystem.slice('plugin:'.length), filters, p);
			} else if (activeSystem === 'RiftboundSQLite') {
				data = await searchRiftbound(filters, p);
			} else if (activeSystem === 'PokemonSQLite') {
				data = await searchPokemon(filters, p);
			} else {
				data = await searchMtg(filters, p);
			}
			// No total-count endpoint for these searches: grow the estimate as the user
			// pages forward (exact once a short page proves the end), and step back if
			// we overshot instead of stranding them on a dead empty page.
			if (data.length === 0 && p > 1) {
				await doSearch(p - 1);
				return;
			}
			results = data;
			// The results scroll apart from the page, so a new page has to bring its own pane
			// back to the top
			resultsPane?.scrollTo({ top: 0 });
			total = data.length < PAGE_SIZE ? (p - 1) * PAGE_SIZE + data.length : p * PAGE_SIZE + 1;
			searched = true;

			if (app.pricingEnabled) {
				const ids = data.map(c => c.id);
				pricesFetcher(activeSystem)?.(ids).then(result => { prices = { ...prices, ...result }; });
			}
		} catch (e) {
			console.error(e);
			searchError = e instanceof Error ? e.message : String(e);
			results = [];
			searched = true;
		} finally {
			loading = false;
		}
	}

	async function addCard(card: AnyCard | CollectionCard, finish = '') {
		const price = addPrice !== '' ? parseFloat(addPrice) : null;
		// The bar applies to whatever card is added next, so it's always in
		// the preferred currency.
		const purchase = price != null && isFinite(price) && price > 0 ? { value: price, currency: preferredCurrency() } : null;
		addPrice = '';
		try {
			await app.withOp(`Adding ${card.name}`, () =>
				deckBoard === null
					? addCardToCollection(collection, card.id, finish, 1, purchase, providerFromActiveSystem(activeSystem))
					// A deck records what is to be played, not a purchase, so the price the
					// collection flow collects is dropped here
					: adjustDeckCard(collection, card.id, finish, deckBoard, 1, providerFromActiveSystem(activeSystem))
			);
			toast = `Added ${card.name}${finish ? ` (${finishLabel(finish, card)})` : ''}`;
			setTimeout(() => toast = '', 2000);
			onAdded?.();
		} catch {
			toast = 'Failed to add card';
			setTimeout(() => toast = '', 2000);
		}
	}

	async function addWanted(card: AnyCard | CollectionCard) {
		try {
			await app.withOp(`Adding ${card.name} to wantlist`, () =>
				adjustWantQuantity(collection, card.id, 1, providerFromActiveSystem(activeSystem))
			);
			toast = `Added ${card.name} (wanted)`;
			setTimeout(() => toast = '', 2000);
			onAdded?.();
		} catch {
			toast = 'Failed to add to wantlist';
			setTimeout(() => toast = '', 2000);
		}
	}

	function onOverlayClick(e: MouseEvent) {
		if ((e.target as HTMLElement).classList.contains('modal-overlay')) onclose();
	}
</script>

<svelte:window onkeydown={(e) => e.key === 'Escape' && onclose()} />

<div class="modal-overlay" onclick={onOverlayClick} onkeydown={(e) => e.key === 'Escape' && onclose()} role="dialog" aria-modal="true" tabindex="-1">
	<div class="modal search-modal">
		<div class="modal-header search-modal-header">
			<h3>Search & Add to "{collection}"</h3>
				<div class="view-toggle" title="Toggle view">
					<button
						class="view-toggle-btn"
						class:active={viewMode === 'grid'}
						onclick={() => viewMode = 'grid'}
						title="Grid view"
					>
						<svg width="14" height="14" viewBox="0 0 14 14" fill="currentColor">
							<rect x="0" y="0" width="6" height="6" rx="1"/>
							<rect x="8" y="0" width="6" height="6" rx="1"/>
							<rect x="0" y="8" width="6" height="6" rx="1"/>
							<rect x="8" y="8" width="6" height="6" rx="1"/>
						</svg>
					</button>
					<button
						class="view-toggle-btn"
						class:active={viewMode === 'list'}
						onclick={() => viewMode = 'list'}
						title="List view"
					>
						<svg width="14" height="14" viewBox="0 0 14 14" fill="currentColor">
							<rect x="0" y="0" width="14" height="2" rx="1"/>
							<rect x="0" y="4" width="14" height="2" rx="1"/>
							<rect x="0" y="8" width="14" height="2" rx="1"/>
							<rect x="0" y="12" width="14" height="2" rx="1"/>
						</svg>
					</button>
				</div>
			<button class="btn btn-ghost btn-icon" onclick={onclose} title="Close">✕</button>
		</div>
		<!-- Purchase price bar. Hidden for a deck: adding a card to a deck
		     records an intention to play it, not a purchase. -->
		{#if deckBoard === null}
		<div style="padding: 8px 20px; border-bottom: 1px solid var(--border); background: var(--surface); display:flex; align-items:center; gap:8px; flex-wrap: wrap;">
			<span style="font-size:0.82rem; color:var(--text2);">Purchase price for next add:</span>
			<span style="color:var(--text2);">{currencySymbol()}</span>
			<input
				type="number" min="0" step="0.01" placeholder="optional"
				class="input" style="width:110px; height:28px; padding:3px 8px; font-family:'JetBrains Mono',monospace; font-size:0.82rem;"
				bind:value={addPrice}
			/>
			{#if addPrice}
				<button class="btn btn-ghost btn-sm" onclick={() => addPrice = ''}>Clear</button>
			{/if}
		</div>
		{/if}
		<!-- The form and the results scroll on their own, so paging through results never carries
		     the form out of reach, and a long form never pushes the results down -->
		<div class="modal-body search-modal-body">
			<div class="search-modal-form">
				<SearchPanel
					{filters}
					onfilters={(f) => filters = f}
					onsubmit={() => doSearch(1)}
					systems={app.systems}
					plugins={app.plugins}
					{activeSystem}
					onSystemChange={handleSystemChange}
					onUniqueChange={() => { if (searched) doSearch(1); }}
					compact
				/>
			</div>

			<div class="search-modal-results" bind:this={resultsPane}>
				{#if toast}
					<div class="toast success" style="margin-bottom: 12px;">{toast}</div>
				{/if}

				{#if searchError}
					<div style="background: color-mix(in srgb, var(--danger) 15%, transparent); border: 1px solid var(--danger); border-radius: var(--radius); padding: 12px 14px; margin-bottom: 12px; color: var(--danger);">
						Search failed: {searchError}
					</div>
				{/if}

				{#if loading}
					<div class="loading-row"><div class="spinner"></div> Searching…</div>
				{:else if !searched}
					<div class="empty-state">
						<div class="empty-state-icon">🔍</div>
						<div class="empty-state-text">Enter search terms and press Search</div>
					</div>
				{:else if results.length === 0 && !searchError}
					<div class="empty-state">
						<div class="empty-state-icon">📭</div>
						<div class="empty-state-text">No cards found</div>
					</div>
				{:else if results.length > 0}
					<CardResultsList
						cards={results}
						{viewMode}
						listHeaders={[
							{ field: '', label: '' },
							{ field: '', label: 'Set' },
							{ field: '', label: 'Name' },
							{ field: '', label: 'R' },
							{ field: '', label: 'Price' },
							{ field: '', label: '' }
						]}
						keyFn={(c) => c.id}
						{collection}
						{prices}
						onAdd={(c) => addCard(c)}
						onAddFinish={(c, finish) => addCard(c, finish)}
						onAddWanted={deckBoard === null ? (c) => addWanted(c) : undefined}
						onclick={(c) => detailCard = c as AnyCard}
						{total}
						{page}
						onPageChange={(p) => doSearch(p)}
						gridClass="card-grid search-modal-grid"
						listClass="card-list card-list-search"
					/>
				{/if}
			</div>
		</div>
	</div>
</div>

{#if detailCard}
	<CardDetailModal card={detailCard} onclose={() => detailCard = null} />
{/if}

<style>
	.search-modal-header {
		flex-wrap: wrap;
		gap: 10px;
	}

	.search-modal-header h3 {
		flex: 1;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	/* Sized to the viewport, so the two columns below can scroll inside it rather than the
	   overlay scrolling the whole modal */
	.search-modal {
		display: flex;
		flex-direction: column;
		height: calc(100vh - 80px);
		height: calc(100dvh - 80px);
	}

	.search-modal-body {
		display: grid;
		grid-template-columns: 280px 1fr;
		gap: 20px;
		flex: 1;
		min-height: 0;
		padding-top: 0;
		padding-bottom: 0;
	}

	.search-modal-form,
	.search-modal-results {
		min-height: 0;
		overflow-y: auto;
		overscroll-behavior: contain;
		padding: 20px 0;
	}

	/* Room for the scrollbar, so it doesn't sit on top of the fields */
	.search-modal-form { padding-right: 8px; }

	.search-modal-grid {
		padding: 0;
		grid-template-columns: repeat(auto-fill, minmax(140px, 1fr));
		gap: 10px;
	}

	@media (max-width: 720px) {
		/* Stacked, there isn't the height for two scrolling panes: the modal scrolls as one */
		.search-modal { max-width: 100%; height: auto; }
		.search-modal-body { grid-template-columns: 1fr; gap: 12px; padding: 14px; }
		.search-modal-form, .search-modal-results { overflow-y: visible; padding: 0; }
	}

	@media (max-width: 768px) {
		.search-modal-grid { grid-template-columns: repeat(2, 1fr); }
	}
</style>
