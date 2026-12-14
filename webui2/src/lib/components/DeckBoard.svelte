<script lang="ts">
	// One board of a deck: its cards plus the controls for changing quantities and shuffling
	// cards between boards. Honours the global grid/list/art toggle, like every other card view; in
	// art view the side panel belongs to the page, since it is shared by every board.
	//
	// Deliberately not CardResultsList: a deck row has no price column but does have a board and
	// an availability note, so reusing the collection row would have meant adding a deck flag to it
	// and to everything it renders.
	import type { CardAvailability, DeckCard, TransferDirection } from '$lib/types';
	import { bannedFormats, deckRowKey, deckSlots, finishLabel } from '$lib/types';
	import { app } from '$lib/state.svelte';
	import CardImageTooltip from './CardImageTooltip.svelte';
	import DeckTile from './DeckTile.svelte';
	import CardArtTile from './CardArtTile.svelte';
	import SetTooltip from './SetTooltip.svelte';

	interface Props {
		deck: string;
		board: string;
		cards: DeckCard[];
		/** Keyed by card id; absent while the lookup is still in flight. */
		availability?: Record<string, CardAvailability>;
		/** Every board this deck has, for the "move to" control. */
		boards: string[];
		/** Plain collections, for the "take from" control. */
		collections?: string[];
		onAdjust: (card: DeckCard, delta: number, field?: 'quantity' | 'wantQuantity') => void;
		onMove: (card: DeckCard, toBoard: string) => void;
		onTransfer?: (card: DeckCard, collection: string, direction: TransferDirection) => void;
		onclick?: (card: DeckCard) => void;
		/** Art view: the hovered card, for the page's side panel. */
		onhover?: (card: DeckCard) => void;
		/** Art view: `deckRowKey` of the card the side panel shows. */
		activeKey?: string | null;
		/** The row being dragged, from whichever board; null when nothing is. */
		dragging?: DeckCard | null;
		/**
		 * Every row travelling with the drag: the selection, when the dragged row is part of it,
		 * otherwise just the dragged row.
		 */
		dragGroup?: DeckCard[];
		ondragcard?: (card: DeckCard | null) => void;
		/** A row was dropped on this board; moves every copy of it here. */
		ondropcard?: (card: DeckCard, toBoard: string) => void;
		/** Mark cards banned in any format, and Game Changers. */
		highlight?: boolean;
		/** `deckRowKey`s of the rows picked for a bulk action. */
		selected?: Set<string>;
		/** How many rows are picked across every board, for the multi-card drag label. */
		selectionSize?: number;
	}

	let {
		deck, board, cards, availability = {}, boards, collections = [],
		onAdjust, onMove, onTransfer, onclick, onhover, activeKey = null,
		dragging = null, dragGroup = dragging ? [dragging] : [], ondragcard, ondropcard, highlight = false,
		selected = new Set(), selectionSize = 0
	}: Props = $props();

	/** What the highlight marks a card with: the formats it's banned in, and whether it's a Game Changer. */
	function flagsOf(card: DeckCard): { banned: string[]; gameChanger: boolean } {
		if (!highlight) return { banned: [], gameChanger: false };
		return { banned: bannedFormats(card), gameChanger: !!card.isGameChanger };
	}

	// Dragging only means something with somewhere else to drop
	const canDrag = $derived(!!ondropcard && boards.length > 1);
	// A drop that would move nothing (every dragged row is already here) isn't offered
	const acceptsDrop = $derived(!!dragging && dragGroup.some((c) => (c.board ?? '') !== board));
	const draggingKeys = $derived(new Set(dragGroup.map(deckRowKey)));

	/**
	 * Dragging several cards: the browser's ghost would show only the one under the pointer, so
	 * it's replaced with a label saying how many are going.
	 */
	function groupDragImage(e: DragEvent, count: number) {
		const label = document.createElement('div');
		label.className = 'deck-drag-count';
		label.textContent = `${count} cards`;
		document.body.appendChild(label);
		e.dataTransfer?.setDragImage(label, -8, -8);
		// The browser takes its snapshot during dragstart, so the element can go straight after
		setTimeout(() => label.remove(), 0);
	}
	let dropHover = $state(0);

	function dragStart(e: DragEvent, card: DeckCard) {
		// Shift-dragging from a card draws a selection box instead, which the page handles
		if (e.shiftKey) { e.preventDefault(); return; }
		if (!e.dataTransfer) return;
		e.dataTransfer.effectAllowed = 'move';
		// Firefox won't start a drag without some data; the row itself travels in `dragging`
		e.dataTransfer.setData('text/plain', card.name ?? card.id);
		if (selected.has(deckRowKey(card)) && selectionSize > 1) groupDragImage(e, selectionSize);
		ondragcard?.(card);
	}

	function dragOver(e: DragEvent) {
		if (!acceptsDrop) return;
		e.preventDefault();
		if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
	}

	function drop(e: DragEvent) {
		dropHover = 0;
		if (!acceptsDrop || !dragging) return;
		e.preventDefault();
		const card = dragging;
		ondragcard?.(null);
		ondropcard?.(card, board);
	}

	/** Art view badge: have/want while slots are unfilled, else the pile size. */
	function artBadge(card: DeckCard): string | null {
		const foil = card.finish ? '✦' : '';
		const have = card.quantity ?? 0, want = card.wantQuantity ?? 0;
		if (want > have) return `${have}/${want}${foil}`;
		return have > 1 || foil ? `×${have}${foil}` : null;
	}

	// Wanting four and holding three is four cards of the board, not seven.
	const count = $derived(cards.reduce((n, c) => n + deckSlots(c), 0));
	const otherBoards = $derived(boards.filter((b) => b !== board));
	const canTransfer = $derived(!!onTransfer && collections.length > 0);

	/**
	 * Copies of this card sitting in *other* built decks.
	 *
	 * The deck being viewed is excluded: naming it is noise, and the other decks
	 * are the ones that would have to be raided.
	 */
	function elsewhere(card: DeckCard) {
		return (availability[card.id]?.holdings ?? []).filter((h) => h.deck !== deck);
	}

	function shortfall(card: DeckCard): number {
		const a = availability[card.id];
		if (!a) return 0;
		return Math.max(0, a.committed - a.owned);
	}

	/** Which collections hold a copy, so a wanted card says where to go and find one. */
	function inCollections(card: DeckCard) {
		return availability[card.id]?.copies ?? [];
	}
</script>

{#snippet flagPills(flags: { banned: string[]; gameChanger: boolean }, where: string)}
	{#if flags.banned.length > 0 || flags.gameChanger}
		<div class="deck-flags {where}">
			{#if flags.banned.length > 0}
				<span class="deck-flag deck-flag-banned" title="Banned in {flags.banned.join(', ')}">Banned</span>
			{/if}
			{#if flags.gameChanger}
				<span class="deck-flag deck-flag-gc" title="On the Commander Game Changers list">Game Changer</span>
			{/if}
		</div>
	{/if}
{/snippet}

<!-- The whole board is the drop target, so a card can land on an empty board or between
     tiles. `dropHover` counts enter/leave pairs, since entering a child leaves the parent. -->
<section
	class="deck-board"
	class:drop-target={acceptsDrop}
	class:drop-hover={acceptsDrop && dropHover > 0}
	aria-label="{board} board"
	ondragenter={() => acceptsDrop && dropHover++}
	ondragleave={() => acceptsDrop && (dropHover = Math.max(0, dropHover - 1))}
	ondragover={dragOver}
	ondrop={drop}
>
	<header class="deck-board-header">
		<h2 class="deck-board-title">{board}</h2>
		<span class="deck-board-count">{count} card{count === 1 ? '' : 's'}</span>
	</header>

	{#if cards.length === 0}
		<p class="deck-board-empty">
			{acceptsDrop
				? `Drop here to move ${dragGroup.length > 1 ? 'them' : 'it'} to this board.`
				: 'Nothing on this board yet.'}
		</p>
	{:else if app.viewMode === 'art'}
		<!-- One tile per row, its slots stacked; unfilled slots are in the badge
		     ("1/4") and a row with nothing held yet is dimmed. -->
		<div class="art-grid">
			{#each cards as card (deckRowKey(card))}
				{@const flags = flagsOf(card)}
				<div
					class="deck-drag"
					data-deck-key={deckRowKey(card)}
					class:selected={selected.has(deckRowKey(card))}
					class:flag-banned={flags.banned.length > 0}
					class:flag-gc={flags.gameChanger}
					class:dragging={draggingKeys.has(deckRowKey(card))}
					draggable={canDrag}
					role="presentation"
					ondragstart={(e) => dragStart(e, card)}
					ondragend={() => ondragcard?.(null)}
				>
				{@render flagPills(flags, 'deck-flags-art')}
				<CardArtTile
					{card}
					copies={deckSlots(card)}
					badge={artBadge(card)}
					badgeMuted={(card.quantity ?? 0) < (card.wantQuantity ?? 0)}
					faded={(card.quantity ?? 0) === 0}
					active={activeKey === deckRowKey(card)}
					onhover={() => onhover?.(card)}
					onclick={() => onclick?.(card)}
				/>
				</div>
			{/each}
		</div>
	{:else if app.viewMode !== 'list'}
		<div class="card-grid">
			{#each cards as card (deckRowKey(card))}
				{@const flags = flagsOf(card)}
				<div
					class="deck-drag"
					data-deck-key={deckRowKey(card)}
					class:selected={selected.has(deckRowKey(card))}
					class:flag-banned={flags.banned.length > 0}
					class:flag-gc={flags.gameChanger}
					class:dragging={draggingKeys.has(deckRowKey(card))}
					draggable={canDrag}
					role="presentation"
					ondragstart={(e) => dragStart(e, card)}
					ondragend={() => ondragcard?.(null)}
				>
				{@render flagPills(flags, 'deck-flags-tile')}
				<DeckTile
					{card}
					{otherBoards}
					others={elsewhere(card)}
					short={shortfall(card)}
					owned={inCollections(card)}
					{onAdjust}
					{onMove}
					{onclick}
				/>
				</div>
			{/each}
		</div>
	{:else}
		<!-- Each row is its own grid, so the columns line up only if every row has the same ones;
		     both dropdowns depend on the board rather than the card, so they always do -->
		<div class="deck-row-list" class:has-move={otherBoards.length > 0} class:has-transfer={canTransfer}>
			{#each cards as card (deckRowKey(card))}
				{@const others = elsewhere(card)}
				{@const short = shortfall(card)}
				{@const owned = inCollections(card)}
				{@const missing = Math.max(0, (card.wantQuantity ?? 0) - (card.quantity ?? 0))}
				{@const flags = flagsOf(card)}
				<div
					class="deck-row"
					data-deck-key={deckRowKey(card)}
					class:selected={selected.has(deckRowKey(card))}
					aria-selected={selected.has(deckRowKey(card))}
					class:flag-banned={flags.banned.length > 0}
					class:flag-gc={flags.gameChanger}
					class:dragging={draggingKeys.has(deckRowKey(card))}
					role="row"
					tabindex="0"
					draggable={canDrag}
					ondragstart={(e) => dragStart(e, card)}
					ondragend={() => ondragcard?.(null)}
					onclick={() => onclick?.(card)}
					onkeydown={(e) => e.key === 'Enter' && onclick?.(card)}
				>
					<div class="deck-row-name">
						<CardImageTooltip {card} />
						{#if card.finish}
							<span class="deck-row-finish">{finishLabel(card.finish, card)}</span>
						{/if}
					</div>

					<div class="deck-row-set mono"><SetTooltip setCode={card.setCode} /></div>

					<div class="deck-row-note">
						{#if flags.banned.length > 0}
							<span class="deck-badge deck-badge-warn" title="Banned in {flags.banned.join(', ')}">Banned</span>
						{/if}
						{#if flags.gameChanger}
							<span class="deck-badge deck-badge-gc" title="On the Commander Game Changers list">Game Changer</span>
						{/if}
						{#if missing > 0}
							<span class="deck-badge deck-badge-want" title="Slots this board still has to fill">
								{missing} to find
							</span>
						{/if}
						<!-- The review's case: say not just that copies are missing, but where to find them -->
						{#each owned as c (c.collection)}
							<span class="deck-badge" title="Copies you own in this collection">
								{c.quantity} in {c.collection}
							</span>
						{/each}
						{#if short > 0}
							<span class="deck-badge deck-badge-warn" title="More copies are committed to built decks than you own">
								⚠ {short} short
							</span>
						{/if}
						{#each others as h (h.deck + ':' + h.board + ':' + h.finish)}
							<span class="deck-badge" title="This many copies are in a deck that's currently built">
								{h.quantity} in {h.deck}{h.location ? ` (${h.location})` : ''}
							</span>
						{/each}
					</div>

					<div class="deck-row-controls" role="presentation" onclick={(e) => e.stopPropagation()}>
						<div class="qty-group">
							<span class="qty-label" title="Copies this deck has to hand">Have</span>
							<div class="qty-row">
								<button class="qty-btn" disabled={(card.quantity ?? 0) <= 0} onclick={() => onAdjust(card, -1)}>−</button>
								<span class="qty-val">{card.quantity ?? 0}</span>
								<button class="qty-btn add" onclick={() => onAdjust(card, 1)}>+</button>
							</div>
						</div>

						<div class="qty-group">
							<span class="qty-label" title="Copies this deck calls for">Want</span>
							<div class="qty-row">
								<button
									class="qty-btn"
									disabled={(card.wantQuantity ?? 0) <= 0}
									onclick={() => onAdjust(card, -1, 'wantQuantity')}
								>−</button>
								<span class="qty-val">{card.wantQuantity ?? 0}</span>
								<button class="qty-btn add" onclick={() => onAdjust(card, 1, 'wantQuantity')}>+</button>
							</div>
						</div>
					</div>

					{#if otherBoards.length > 0}
						<div class="deck-row-select" role="presentation" onclick={(e) => e.stopPropagation()}>
							<select
								class="deck-move-select"
								title="Move one copy to another board"
								value=""
								onchange={(e) => {
									const target = e.currentTarget.value;
									e.currentTarget.value = '';
									if (target) onMove(card, target);
								}}
							>
								<option value="">Move to…</option>
								{#each otherBoards as b (b)}
									<option value={b}>{b}</option>
								{/each}
							</select>
						</div>
					{/if}

					{#if onTransfer && canTransfer}
						<div class="deck-row-select" role="presentation" onclick={(e) => e.stopPropagation()}>
							<!-- A transfer, unlike the steppers above: the copy leaves the collection.
							     Each option carries its direction by name, so the two halves of the
							     list can't be told apart by a sign. -->
							<select
								class="deck-move-select"
								title="Move a physical copy in from a collection, or give one back"
								value=""
								onchange={(e) => {
									const choice = e.currentTarget.value;
									e.currentTarget.value = '';
									if (!choice) return;
									const separator = choice.indexOf(':');
									onTransfer(
										card,
										choice.slice(separator + 1),
										choice.slice(0, separator) as TransferDirection
									);
								}}
							>
								<option value="">Collection…</option>
								{#each collections as c (c)}
									<option value={'intoDeck:' + c}>Take 1 from {c}</option>
								{/each}
								{#each collections as c (c)}
									<option value={'outOfDeck:' + c} disabled={(card.quantity ?? 0) <= 0}>
										Give 1 to {c}
									</option>
								{/each}
							</select>
						</div>
					{/if}
				</div>
			{/each}
		</div>
	{/if}
</section>
