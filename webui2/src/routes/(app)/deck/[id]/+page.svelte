<script lang="ts">
	// A deck's page. Separate from the collection page rather than a mode of it: a deck has boards
	// and a build state but no prices, purchase history, or pagination, so sharing the route would
	// have meant a screen full of controls that don't apply.
	import { page } from '$app/stores';
	import { goto } from '$app/navigation';
	import DeckBoard from '$lib/components/DeckBoard.svelte';
	import SearchModal from '$lib/components/SearchModal.svelte';
	import ConfirmDialog from '$lib/components/ConfirmDialog.svelte';
	import ShareLinksModal from '$lib/components/ShareLinksModal.svelte';
	import CardDetailModal from '$lib/components/CardDetailModal.svelte';
	import CardArtPanel from '$lib/components/CardArtPanel.svelte';
	import ArtZoomSlider from '$lib/components/ArtZoomSlider.svelte';
	import ConvertedTotal from '$lib/components/ConvertedTotal.svelte';
	import { formatMoney, formatMoneyList } from '$lib/currency.svelte';
	import {
		getDeckCards, adjustDeckCard, moveDeckCard, transferDeckCard,
		getDeckBoards, addDeckBoard, renameDeckBoard, deleteDeckBoard, reorderDeckBoards,
		getDeckMeta, setDeckMeta, getCardAvailability, getDeckValue,
		renameCollection, deleteCollection, setCollectionKind, invalidateCache
	} from '$lib/api';
	import { app, artZoomStyle } from '$lib/state.svelte';
	import { deckRowKey, deckSlots, deckSorts, finishLabel, isDeck, sortDeckCards } from '$lib/types';
	import type {
		DeckSort,
		CardAvailability,
		DeckBoard as DeckBoardInfo,
		DeckCard,
		DeckMeta,
		TransferDirection,
		ValueBreakdown
	} from '$lib/types';

	const deckId = $derived(decodeURIComponent($page.params.id ?? ''));

	let cards = $state<DeckCard[]>([]);
	let boardInfo = $state<DeckBoardInfo[]>([]);
	let meta = $state<DeckMeta>({ built: false, location: null, notes: null });
	let availability = $state<Record<string, CardAvailability>>({});
	let loading = $state(true);
	let searchOpen = $state(false);
	// The detail modal tracks its row by key, so Have/Want edits made from it
	// show straight away. Once both counts reach zero the row is dropped from
	// `cards`; keep showing the opened copy, at zero, so it can be added back.
	let detailOpened = $state<DeckCard | null>(null);
	const detailCard = $derived.by(() => {
		if (!detailOpened) return null;
		const key = deckRowKey(detailOpened);
		return cards.find((c) => deckRowKey(c) === key) ?? { ...detailOpened, quantity: 0, wantQuantity: 0 };
	});
	// The row being dragged between boards, shared by every board so each can tell whether it
	// is a valid drop target.
	let dragged = $state<DeckCard | null>(null);

	// Browsers don't reliably scroll the window during a drag, so a long deck would leave the
	// other boards out of reach. Near the top or bottom edge, scroll at a speed that grows the
	// closer the pointer gets. The top edge starts below the sticky header and toolbar, which
	// cover the page. Drawing a selection box scrolls the same way.
	const EDGE = 80;
	const MAX_SPEED = 24;
	function edgeSpeed(y: number): number {
		const top = (document.querySelector('.deck-toolbar') ?? document.querySelector('.main-header'))
			?.getBoundingClientRect().bottom ?? 0;
		const bottom = window.innerHeight;
		if (y < top + EDGE) return -MAX_SPEED * Math.min(1, (top + EDGE - y) / EDGE);
		if (y > bottom - EDGE) return MAX_SPEED * Math.min(1, (y - (bottom - EDGE)) / EDGE);
		return 0;
	}
	$effect(() => {
		if (!dragged) return;
		let y: number | null = null;
		let frame = 0;
		const track = (e: DragEvent) => { y = e.clientY; };
		// Leaving the window stops the scrolling rather than keeping the last speed going
		const leave = (e: DragEvent) => { if (!e.relatedTarget) y = null; };
		const stop = () => { dragged = null; };
		const tick = () => {
			if (y !== null) {
				const speed = edgeSpeed(y);
				if (speed) window.scrollBy(0, speed);
			}
			frame = requestAnimationFrame(tick);
		};
		document.addEventListener('dragover', track);
		document.addEventListener('dragleave', leave);
		// A drop outside every board, or a cancelled drag, still has to end the scrolling
		document.addEventListener('drop', stop);
		document.addEventListener('dragend', stop);
		frame = requestAnimationFrame(tick);
		return () => {
			cancelAnimationFrame(frame);
			document.removeEventListener('dragover', track);
			document.removeEventListener('dragleave', leave);
			document.removeEventListener('drop', stop);
			document.removeEventListener('dragend', stop);
		};
	});
	// ── selection ────────────────────────────────────────────────────────────
	//
	// Rows picked for a bulk move, by `deckRowKey`. Drawn with a box: dragging from anywhere
	// between the cards, or Shift-dragging from on one (a plain drag from a card moves it between
	// boards). Ctrl/Cmd-click toggles one card; Shift or Ctrl/Cmd while drawing adds to what's
	// already picked rather than starting over.
	let selected = $state<Set<string>>(new Set());
	// A row that's gone (deleted, or moved and so re-keyed) can't stay picked
	const selectedCards = $derived(cards.filter((c) => selected.has(deckRowKey(c))));
	let selectMoveTo = $state('');

	/** The box being drawn, in viewport coordinates; null when there isn't one. */
	let marquee = $state<{ x: number; y: number; w: number; h: number } | null>(null);
	let boardsEl = $state<HTMLElement | null>(null);
	// Set when a box has just been drawn, so the click that ends it doesn't also open a card
	let swallowClick = false;
	// Below this many pixels of movement a press is a click, not a box
	const MARQUEE_THRESHOLD = 4;

	function startMarquee(e: PointerEvent) {
		if (e.button !== 0 || e.pointerType === 'touch') return;
		const target = e.target as HTMLElement;
		// Controls keep their own behaviour, and a plain press on a card is a drag or a click
		if (target.closest('button, select, input, textarea, a, label, [role="checkbox"]')) return;
		const onCard = !!target.closest('[data-deck-key]');
		if (onCard && !e.shiftKey) return;
		if (!onCard) e.preventDefault(); // no text selection while drawing

		const additive = e.shiftKey || e.ctrlKey || e.metaKey;
		const base = additive ? new Set(selected) : new Set<string>();
		// The anchor is in page coordinates, so it stays put while the window scrolls
		const startX = e.clientX + window.scrollX;
		const startY = e.clientY + window.scrollY;
		let x = e.clientX, y = e.clientY;
		let moved = false;
		let frame = 0;
		// Shift-dragging over a list row would otherwise select its text as well
		document.documentElement.classList.add('deck-selecting');

		const update = () => {
			const ax = startX - window.scrollX, ay = startY - window.scrollY;
			const left = Math.min(ax, x), top = Math.min(ay, y);
			const right = Math.max(ax, x), bottom = Math.max(ay, y);
			marquee = { x: left, y: top, w: right - left, h: bottom - top };
			const next = new Set(base);
			for (const el of boardsEl?.querySelectorAll<HTMLElement>('[data-deck-key]') ?? []) {
				const r = el.getBoundingClientRect();
				if (r.right >= left && r.left <= right && r.bottom >= top && r.top <= bottom) {
					next.add(el.dataset.deckKey!);
				}
			}
			selected = next;
		};
		const move = (ev: PointerEvent) => {
			x = ev.clientX;
			y = ev.clientY;
			if (!moved && Math.hypot(x - e.clientX, y - e.clientY) < MARQUEE_THRESHOLD) return;
			if (!moved) {
				moved = true;
				frame = requestAnimationFrame(tick);
			}
			update();
		};
		// Keeps scrolling, and the box growing with it, while the pointer rests near an edge
		const tick = () => {
			const speed = edgeSpeed(y);
			if (speed) {
				window.scrollBy(0, speed);
				update();
			}
			frame = requestAnimationFrame(tick);
		};
		const end = () => {
			cancelAnimationFrame(frame);
			window.removeEventListener('pointermove', move);
			window.removeEventListener('pointerup', end);
			window.removeEventListener('pointercancel', end);
			marquee = null;
			document.documentElement.classList.remove('deck-selecting');
			if (moved) {
				swallowClick = true;
				// The click, if there is one, comes straight after pointerup
				setTimeout(() => (swallowClick = false), 0);
			} else if (!onCard && !additive) {
				// A plain click on empty space lets go of the selection
				selected = new Set();
			}
		};
		window.addEventListener('pointermove', move);
		window.addEventListener('pointerup', end);
		window.addEventListener('pointercancel', end);
	}

	// Capture phase, so it gets there before a card's own click opens its details
	function selectionClick(e: MouseEvent) {
		if (swallowClick) {
			swallowClick = false;
			e.stopPropagation();
			e.preventDefault();
			return;
		}
		if (!(e.ctrlKey || e.metaKey)) return;
		const target = e.target as HTMLElement;
		if (target.closest('button, select, input, textarea, a, [role="checkbox"]')) return;
		const key = target.closest<HTMLElement>('[data-deck-key]')?.dataset.deckKey;
		if (!key) return;
		e.stopPropagation();
		e.preventDefault();
		const next = new Set(selected);
		if (next.has(key)) next.delete(key);
		else next.add(key);
		selected = next;
	}

	// Dragging a selected card takes the whole selection with it; dragging any other card takes
	// only that one, and leaves the selection as it was
	const dragGroup = $derived(
		!dragged ? []
			: selected.has(deckRowKey(dragged)) && selectedCards.length > 1 ? selectedCards
			: [dragged]
	);

	function dropCards(card: DeckCard, toBoard: string) {
		if (selected.has(deckRowKey(card)) && selectedCards.length > 1) moveSelected(toBoard);
		else moveRow(card, toBoard);
	}

	/** Moves every picked row, Have and Want alike, to `toBoard`. */
	async function moveSelected(toBoard: string) {
		const rows = selectedCards.filter((c) => (c.board ?? '') !== toBoard);
		if (rows.length === 0) return;
		actionError = '';
		try {
			// One at a time: two rows of the same card and finish merge into one on the
			// destination board, and concurrent writes to that row would race
			await app.withOp(`Moving ${rows.length} card${rows.length === 1 ? '' : 's'} to ${toBoard}`, async () => {
				for (const card of rows) {
					await moveDeckCard(
						deckId, card.id, card.finish ?? '', card.board ?? '', toBoard,
						card.quantity ?? 0, card.wantQuantity ?? 0
					);
				}
			});
			selected = new Set();
		} catch (e) {
			console.error('[gathers] deck bulk move failed:', e);
			actionError = `Couldn't move every selected card. ${e}`;
		} finally {
			// Even a partial failure has moved some, so the list is reloaded either way
			cards = await getDeckCards(deckId);
		}
	}

	// A different deck starts with nothing picked
	$effect(() => {
		deckId;
		selected = new Set();
	});

	// The toolbar sticks under the site header, whose height changes with the window width (it
	// wraps on a phone), so it's measured rather than assumed. The art panel then sticks under both.
	let headerHeight = $state(0);
	let toolbarHeight = $state(0);
	$effect(() => {
		const header = document.querySelector<HTMLElement>('.main-header');
		if (!header) return;
		const observer = new ResizeObserver(() => (headerHeight = header.offsetHeight));
		observer.observe(header);
		headerHeight = header.offsetHeight;
		return () => observer.disconnect();
	});

	// Art view's side panel: the last hovered row across every board.
	let hoveredKey = $state<string | null>(null);
	const hovered = $derived(cards.find((c) => deckRowKey(c) === hoveredKey) ?? cards[0] ?? null);
	const hoveredAvailability = $derived(hovered ? availability[hovered.id] : undefined);
	const hoveredElsewhere = $derived(
		(hoveredAvailability?.holdings ?? []).filter((h) => h.deck !== deckId)
	);
	const hoveredShort = $derived(
		hoveredAvailability ? Math.max(0, hoveredAvailability.committed - hoveredAvailability.owned) : 0
	);
	let valueBreakdown = $state<ValueBreakdown | null>(null);
	let valueHover = $state(false);
	const currencyTotals = $derived(
		(valueBreakdown?.currencies ?? []).map((c) => ({ currency: c.currency, value: c.total_value }))
	);
	// Only the copies still missing: a want is what the owned copies count towards, so wanting
	// four and having three is one card short, not four
	const toCompleteTotals = $derived(
		(valueBreakdown?.currencies ?? []).map((c) => ({ currency: c.currency, value: c.wanted_value }))
	);
	let addBoard = $state('');
	let locationDraft = $state('');
	let savingMeta = $state(false);
	let renaming = $state(false);
	let renameValue = $state('');
	let renameError = $state('');
	// Quantity and board edits are the only mutations here with nowhere to report a failure: the
	// row simply wouldn't move, which reads as an unresponsive button rather than a refusal.
	let actionError = $state('');
	let loadError = $state('');
	let confirmDelete = $state(false);
	let managingBoards = $state(false);
	let newBoardName = $state('');
	let editingBoard = $state<string | null>(null);
	let boardNameDraft = $state('');
	let confirmBoardDelete = $state<string | null>(null);
	let confirmConvert = $state(false);
	let shareOpen = $state(false);

	// How each board is ordered, and whether banned cards and Game Changers stand out. Both are
	// how this browser likes to look at decks rather than part of any one deck, so they persist
	// across decks.
	function stored(key: string): string | null {
		try { return localStorage.getItem(key); } catch { return null; }
	}
	function store(key: string, value: string) {
		try { localStorage.setItem(key, value); } catch { /* not persisted */ }
	}
	let deckSort = $state<DeckSort>(
		deckSorts.find((s) => s.value === stored('gathers-deck-sort'))?.value ?? 'added'
	);
	let highlightFlags = $state(stored('gathers-deck-highlight') === '1');
	$effect(() => store('gathers-deck-sort', deckSort));
	$effect(() => store('gathers-deck-highlight', highlightFlags ? '1' : '0'));
	// Only MTG has legalities and a Game Changers list, so the toggle is offered only for a
	// deck with something it could flag
	const hasLegalities = $derived(cards.some((c) => c.legalities || c.isGameChanger !== undefined));

	// The server owns both the names and the order, so these are its answer rather than something
	// derived from the rows: an empty board is still a board, and the user can reorder them.
	const boards = $derived(boardInfo.map((b) => b.board));
	// Wanting four and holding three is four cards of the deck, not seven.
	const total = $derived(cards.reduce((n, c) => n + deckSlots(c), 0));
	const collections = $derived(app.collections.filter((c) => !isDeck(c)).map((c) => c.id));

	function cardsOn(board: string): DeckCard[] {
		return cards.filter((c) => (c.board ?? '') === board);
	}

	async function load() {
		loading = true;
		loadError = '';
		try {
			const [deckCards, deckBoards, deckMeta] = await Promise.all([
				getDeckCards(deckId),
				getDeckBoards(deckId),
				getDeckMeta(deckId)
			]);
			cards = deckCards;
			boardInfo = deckBoards;
			if (!addBoard || !deckBoards.some((b) => b.board === addBoard)) {
				addBoard = deckBoards[0]?.board ?? '';
			}
			meta = deckMeta;
			locationDraft = deckMeta.location ?? '';
			// One lookup for the whole list rather than one per row.
			availability = await getCardAvailability([...new Set(deckCards.map((c) => c.id))]);
		} catch (e) {
			// Unlike a collection's card list, these endpoints genuinely refuse: 404 for a name
			// that isn't a deck any more, 400 for a collection's name. Without this the page
			// renders "no cards in this deck yet", which is a different claim entirely.
			console.error('[gathers] deck load failed:', e);
			cards = [];
			loadError = String(e);
		} finally {
			loading = false;
		}
	}

	$effect(() => {
		if (app.ready && !app.collectionsEnabled) {
			goto('/search', { replaceState: true });
			return;
		}
		deckId;
		load();
	});

	// An effect rather than a call from `load`: the layout loads the system info at the same time
	// as this page loads its cards, so on a fresh page load `pricingEnabled` can still be false
	// when the cards arrive, and the value would never be fetched. Non-blocking, like a
	// collection's, since prices can take a while and the list doesn't need them.
	$effect(() => {
		deckId;
		valueBreakdown = null;
		refreshValue();
	});

	function refreshValue() {
		if (app.pricingEnabled) {
			getDeckValue(deckId).then((v) => { valueBreakdown = v; });
		}
	}

	async function refreshAvailability() {
		availability = await getCardAvailability([...new Set(cards.map((c) => c.id))]);
	}

	function sameRow(a: DeckCard, b: DeckCard): boolean {
		return a.id === b.id && (a.finish ?? '') === (b.finish ?? '') && (a.board ?? '') === (b.board ?? '');
	}

	/** Changes one of the row's two counts; `field` picks which. */
	async function adjust(card: DeckCard, delta: number, field: 'quantity' | 'wantQuantity' = 'quantity') {
		actionError = '';
		const want = field === 'wantQuantity';
		try {
			await adjustDeckCard(
				deckId,
				card.id,
				card.finish ?? '',
				card.board ?? '',
				want ? 0 : delta,
				card.provider,
				want ? delta : 0
			);
			// The row may be gone already (both counts at zero) when the detail
			// modal brings it back.
			const present = cards.some((c) => sameRow(c, card));
			cards = (present || delta <= 0 ? cards : [...cards, { ...card, quantity: 0, wantQuantity: 0 }])
				.map((c) =>
					sameRow(c, card) ? { ...c, [field]: Math.max(0, (c[field] ?? 0) + delta) } : c
				)
				// A row survives until both counts are gone: giving up the last owned copy leaves
				// the want standing.
				.filter((c) => (c.quantity ?? 0) > 0 || (c.wantQuantity ?? 0) > 0);
			refreshValue();
			// A built deck's contents change what every card is short by.
			if (meta.built) refreshAvailability();
		} catch (e) {
			console.error('[gathers] deck adjust failed:', e);
			actionError = `Couldn't change that quantity. ${e}`;
		}
	}

	async function move(card: DeckCard, toBoard: string) {
		actionError = '';
		try {
			await moveDeckCard(deckId, card.id, card.finish ?? '', card.board ?? '', toBoard, 1);
			// The server moved one copy between two rows; reload rather than reproduce that
			// arithmetic, since the destination row may be new.
			cards = await getDeckCards(deckId);
		} catch (e) {
			console.error('[gathers] deck move failed:', e);
			actionError = `Couldn't move that card. ${e}`;
		}
	}

	/**
	 * Moves a whole row, Have and Want alike, to another board: what dragging a card or picking
	 * a board in its details means, as opposed to the row's "Move to…", which shifts one copy.
	 */
	async function moveRow(card: DeckCard, toBoard: string) {
		if ((card.board ?? '') === toBoard) return;
		actionError = '';
		try {
			await moveDeckCard(
				deckId, card.id, card.finish ?? '', card.board ?? '', toBoard,
				card.quantity ?? 0, card.wantQuantity ?? 0
			);
			cards = await getDeckCards(deckId);
			// The detail modal follows the card to its new board, where it may have merged
			// into a row already there
			if (detailOpened && deckRowKey(detailOpened) === deckRowKey(card)) {
				detailOpened = { ...detailOpened, board: toBoard };
			}
		} catch (e) {
			console.error('[gathers] deck move failed:', e);
			actionError = `Couldn't move that card. ${e}`;
		}
	}

	/**
	 * Moves copies between a collection and this deck.
	 *
	 * Unlike `adjust`, the copies leave the collection, so the deck's own count isn't the only
	 * thing that changed and the list is reloaded wholesale.
	 */
	async function transfer(card: DeckCard, collection: string, direction: TransferDirection) {
		actionError = '';
		try {
			const moved = await transferDeckCard(
				deckId, collection, card.id, card.finish ?? '', card.board ?? '', direction
			);
			if (moved === 0) {
				actionError = direction === 'intoDeck'
					? `'${collection}' hasn't got a copy of ${card.name} to move.`
					: `This board hasn't got a copy of ${card.name} to give back.`;
				return;
			}
			cards = await getDeckCards(deckId);
			refreshValue();
			await refreshAvailability();
		} catch (e) {
			console.error('[gathers] deck transfer failed:', e);
			actionError = `Couldn't move that card. ${e}`;
		}
	}

	// ── boards ───────────────────────────────────────────────────────────────
	//
	// Every board mutation returns the deck's whole board list, so the local copy is replaced
	// rather than patched. Renames and deletions also move cards, so those reload the rows too.

	async function handleAddBoard(e: Event) {
		e.preventDefault();
		const name = newBoardName.trim();
		if (!name) return;
		actionError = '';
		try {
			boardInfo = await addDeckBoard(deckId, name);
			newBoardName = '';
		} catch (err) {
			actionError = `Couldn't add that board. ${err}`;
		}
	}

	async function handleRenameBoard(from: string) {
		const to = boardNameDraft.trim();
		editingBoard = null;
		if (!to || to === from) return;
		actionError = '';
		try {
			boardInfo = await renameDeckBoard(deckId, from, to);
			cards = await getDeckCards(deckId);
			if (addBoard === from) addBoard = to;
		} catch (err) {
			actionError = `Couldn't rename that board. ${err}`;
		}
	}

	async function handleDeleteBoard(board: string) {
		confirmBoardDelete = null;
		actionError = '';
		try {
			boardInfo = await deleteDeckBoard(deckId, board);
			cards = await getDeckCards(deckId);
			if (addBoard === board) addBoard = boardInfo[0]?.board ?? '';
			refreshValue();
			if (meta.built) await refreshAvailability();
		} catch (err) {
			actionError = `Couldn't delete that board. ${err}`;
		}
	}

	async function moveBoard(board: string, delta: number) {
		const order = boards.slice();
		const from = order.indexOf(board);
		const to = from + delta;
		if (from < 0 || to < 0 || to >= order.length) return;
		order.splice(to, 0, ...order.splice(from, 1));
		actionError = '';
		try {
			boardInfo = await reorderDeckBoards(deckId, order);
		} catch (err) {
			actionError = `Couldn't reorder the boards. ${err}`;
		}
	}

	// Turns the deck back into a plain collection, collapsing its boards into one pile
	async function handleConvert() {
		confirmConvert = false;
		try {
			await app.withOp('Converting to collection', () => setCollectionKind(deckId, 'collection'));
			invalidateCache('collections');
			await app.loadCollections();
			goto(`/collection/${encodeURIComponent(deckId)}`);
		} catch (e) {
			console.error('[gathers] deck convert failed:', e);
			actionError = `Couldn't convert this deck. ${e}`;
		}
	}

	// Renaming and deleting are collection operations: a deck is a collection with a kind, and
	// shares that plumbing. They live here rather than in CollectionToolbar because that toolbar
	// also carries share links, purchase history, and filters, none of which mean anything for a
	// deck.
	function startRename() {
		renameValue = deckId;
		renameError = '';
		renaming = true;
	}

	async function handleRename(e: Event) {
		e.preventDefault();
		const newName = renameValue.trim();
		if (!newName || newName === deckId) { renaming = false; return; }
		renameError = '';
		try {
			await app.withOp('Renaming deck', () => renameCollection(deckId, newName));
			invalidateCache('collections');
			await app.loadCollections();
			renaming = false;
			// The deck's cards and build state follow the rename (the foreign keys on deck_cards
			// and deck_meta cascade), so the new page is the same deck under a new name.
			goto(`/deck/${encodeURIComponent(newName)}`);
		} catch (err) {
			renameError = String(err);
		}
	}

	async function handleDelete() {
		confirmDelete = false;
		try {
			await app.withOp('Deleting deck', () => deleteCollection(deckId));
			invalidateCache('collections');
			await app.loadCollections();
			goto('/');
		} catch (e) {
			console.error('[gathers] deck delete failed:', e);
		}
	}

	async function saveMeta(next: Partial<DeckMeta>) {
		actionError = '';
		savingMeta = true;
		try {
			meta = await setDeckMeta(deckId, {
				built: next.built ?? meta.built,
				location: next.location !== undefined ? next.location : meta.location,
				notes: meta.notes
			});
			locationDraft = meta.location ?? '';
			await refreshAvailability();
		} catch (e) {
			console.error('[gathers] deck meta save failed:', e);
			actionError = `Couldn't save the deck's build state. ${e}`;
		} finally {
			savingMeta = false;
		}
	}
</script>

<svelte:window
	onkeydown={(e) => {
		// Escape lets go of the selection, unless a dialog or field is what it's meant for
		if (e.key === 'Escape' && selected.size > 0 && !searchOpen && !detailCard
			&& !(e.target as HTMLElement).closest?.('input, textarea, select')) {
			selected = new Set();
		}
	}}
/>

<svelte:head>
	<title>{deckId} - gatheRs</title>
</svelte:head>

<div>
	<div
		class="toolbar deck-toolbar"
		style="top: {headerHeight}px;"
		bind:offsetHeight={toolbarHeight}
	>
		<button class="btn" onclick={() => (searchOpen = !searchOpen)}>
			{searchOpen ? 'Close search' : 'Search & add'}
		</button>
		<label class="deck-add-board">
			Add to
			<select class="select" bind:value={addBoard}>
				{#each boards as b (b)}
					<option value={b}>{b}</option>
				{/each}
			</select>
		</label>

		<label class="deck-add-board">
			Sort
			<select class="select" bind:value={deckSort}>
				{#each deckSorts as s (s.value)}
					<option value={s.value}>{s.label}</option>
				{/each}
			</select>
		</label>

		{#if hasLegalities}
			<label class="deck-built-toggle" title="Outline cards banned in any format, and cards on the Commander Game Changers list">
				<input type="checkbox" bind:checked={highlightFlags} />
				Highlight banned &amp; Game Changers
			</label>
		{/if}

		<button class="btn" onclick={() => (managingBoards = !managingBoards)}>
			{managingBoards ? 'Done with boards' : 'Edit boards'}
		</button>

		<label class="deck-built-toggle" title="A built deck is assembled in real life, so its cards count as committed">
			<input
				type="checkbox"
				checked={meta.built}
				disabled={savingMeta}
				onchange={(e) => saveMeta({ built: e.currentTarget.checked })}
			/>
			Built
		</label>

		{#if meta.built}
			<input
				class="input deck-location-input"
				placeholder="Where is it? e.g. red deck box"
				bind:value={locationDraft}
				disabled={savingMeta}
				onblur={() => locationDraft !== (meta.location ?? '') && saveMeta({ location: locationDraft || null })}
				onkeydown={(e) => e.key === 'Enter' && e.currentTarget.blur()}
			/>
		{/if}

		<div class="toolbar-sep"></div>

		{#if renaming}
			<form style="display:flex; gap:6px; align-items:center;" onsubmit={handleRename}>
				<!-- svelte-ignore a11y_autofocus -->
				<input
					class="input"
					style="height:34px; padding:4px 10px; width:160px;"
					bind:value={renameValue}
					autofocus
				/>
				<button type="submit" class="btn btn-accent">Save</button>
				<button type="button" class="btn btn-ghost" onclick={() => renaming = false}>✕</button>
				{#if renameError}<span style="color:var(--danger);font-size:0.78rem;">{renameError}</span>{/if}
			</form>
		{:else}
			<button class="btn" onclick={startRename} title="Rename deck">
				<svg width="14" height="14" viewBox="0 0 14 14" fill="none">
					<path d="M2 10.5l1-3L9.5 1.5a1.41 1.41 0 012 2L5 10l-3 .5z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round"/>
					<path d="M8 3l2 2" stroke="currentColor" stroke-width="1.3"/>
				</svg>
				Rename
			</button>
		{/if}

		<!-- A deck is a collection with a kind, so share links work on it unchanged -->
		<button class="btn" onclick={() => shareOpen = true} title="Manage shareable links">
			<svg width="14" height="14" viewBox="0 0 14 14" fill="none">
				<circle cx="3" cy="7" r="1.8" stroke="currentColor" stroke-width="1.3"/>
				<circle cx="11" cy="3" r="1.8" stroke="currentColor" stroke-width="1.3"/>
				<circle cx="11" cy="11" r="1.8" stroke="currentColor" stroke-width="1.3"/>
				<path d="M4.6 6.2L9.4 3.8M4.6 7.8L9.4 10.2" stroke="currentColor" stroke-width="1.3"/>
			</svg>
			Share
		</button>

		<button class="btn" onclick={() => confirmConvert = true} title="Make this a plain collection">
			Convert to collection
		</button>

		<button class="btn btn-danger" onclick={() => confirmDelete = true}>
			<svg width="14" height="14" viewBox="0 0 14 14" fill="currentColor">
				<path d="M2 4h10M5 4V3a1 1 0 011-1h2a1 1 0 011 1v1M11 4l-.9 8.1A1 1 0 019.1 13H4.9a1 1 0 01-1-.9L3 4" stroke="currentColor" stroke-width="1.2" fill="none"/>
			</svg>
			Delete deck
		</button>

		{#if app.viewMode === 'art'}
			<ArtZoomSlider />
		{/if}

		{#if cards.length > 0}
			<!-- Its own line, and there even with nothing selected: if it appeared with the first
			     selected card, the page under a half-drawn box would jump down by its height -->
			<div class="deck-selection-bar" role="toolbar" aria-label="Selected cards">
				{#if selectedCards.length > 0}
					<span class="selection-badge">{selectedCards.length} selected</span>
					<label class="deck-add-board">
						Move to
						<select
							class="select"
							bind:value={selectMoveTo}
							onchange={() => {
								const target = selectMoveTo;
								selectMoveTo = '';
								if (target) moveSelected(target);
							}}
						>
							<option value="">Board…</option>
							{#each boards as b (b)}
								<option value={b} disabled={selectedCards.every((c) => (c.board ?? '') === b)}>{b}</option>
							{/each}
						</select>
					</label>
					<button class="btn btn-sm" onclick={() => (selected = new Set(cards.map(deckRowKey)))}>Select all</button>
					<button class="btn btn-sm btn-ghost" onclick={() => (selected = new Set())}>Clear</button>
				{:else}
					<span class="deck-selection-hint">
						Drag across cards to select them (Shift-drag when starting on a card); Ctrl-click adds or removes one
					</span>
					<button class="btn btn-sm btn-ghost" onclick={() => (selected = new Set(cards.map(deckRowKey)))}>Select all</button>
				{/if}
			</div>
		{/if}
	</div>

	{#if managingBoards}
		<!-- Board names are free-form, so this is a plain text field rather than a fixed set -->
		<div class="deck-board-manager">
			<form class="deck-board-add" onsubmit={handleAddBoard}>
				<input
					class="input"
					placeholder="New board, e.g. Maybeboard or Mainboard:Lands"
					bind:value={newBoardName}
				/>
				<button type="submit" class="btn btn-accent" disabled={!newBoardName.trim()}>Add board</button>
			</form>

			<ul class="deck-board-list">
				{#each boards as b, i (b)}
					<li class="deck-board-row">
						{#if editingBoard === b}
							<!-- svelte-ignore a11y_autofocus -->
							<input
								class="input"
								bind:value={boardNameDraft}
								autofocus
								onblur={() => handleRenameBoard(b)}
								onkeydown={(e) => {
									if (e.key === 'Enter') e.currentTarget.blur();
									if (e.key === 'Escape') editingBoard = null;
								}}
							/>
						{:else}
							<span class="deck-board-row-name">{b}</span>
							<span class="deck-board-row-count">
								{cardsOn(b).reduce((n, c) => n + deckSlots(c), 0)}
							</span>
						{/if}

						<button
							class="btn btn-sm btn-ghost"
							disabled={i === 0}
							title="Move up"
							onclick={() => moveBoard(b, -1)}
						>↑</button>
						<button
							class="btn btn-sm btn-ghost"
							disabled={i === boards.length - 1}
							title="Move down"
							onclick={() => moveBoard(b, 1)}
						>↓</button>
						<button
							class="btn btn-sm"
							onclick={() => { editingBoard = b; boardNameDraft = b; }}
						>Rename</button>
						<button
							class="btn btn-sm btn-danger"
							onclick={() => confirmBoardDelete = b}
						>Delete</button>
					</li>
				{/each}
			</ul>
		</div>
	{/if}

	<div class="page-header" style="padding-bottom: 8px;">
		<h1 class="page-title">{deckId}</h1>
		{#if !loading}
			<span class="page-subtitle">{total.toLocaleString()} card{total !== 1 ? 's' : ''}</span>
			{#if meta.built}
				<span class="deck-badge deck-badge-built">
					Built{meta.location ? ` (${meta.location})` : ''}
				</span>
			{/if}
		{/if}
		{#if valueBreakdown}
			<span
				class="page-subtitle"
				role="status"
				aria-label="Deck value"
				style="margin-left: auto; position: relative;"
				onmouseenter={() => valueHover = true}
				onmouseleave={() => valueHover = false}
			>
				≈ {formatMoneyList(currencyTotals) || formatMoney(0)}
				<ConvertedTotal items={currencyTotals} />
				{#if valueHover}
					<!-- No profit rows, unlike a collection's: purchase history stays with the
					     collection a copy was bought into -->
					<div class="value-breakdown-tooltip">
						{#if valueBreakdown.priced_count != null && valueBreakdown.total_count != null}
							<div class="vb-row">
								<span class="vb-label">Priced</span>
								<span class="vb-val">{valueBreakdown.priced_count} / {valueBreakdown.total_count}</span>
							</div>
						{/if}
						{#if toCompleteTotals.some((m) => m.value > 0)}
							<div class="vb-row">
								<span class="vb-label" title="Price of the wanted copies the deck doesn't have yet">To complete</span>
								<span class="vb-val">{formatMoneyList(toCompleteTotals)}</span>
							</div>
						{/if}
					</div>
				{/if}
			</span>
		{/if}
	</div>

	{#if actionError}
		<div class="deck-action-error" role="alert">
			{actionError}
			<button type="button" class="btn btn-sm btn-ghost" onclick={() => actionError = ''}>✕</button>
		</div>
	{/if}

	{#if loading && cards.length === 0}
		<div class="loading-row"><div class="spinner"></div> Loading…</div>
	{:else if loadError}
		<div class="empty-state">
			<div class="empty-state-icon">⚠</div>
			<div class="empty-state-text">Couldn't load this deck. {loadError}</div>
		</div>
	{:else if !loading && cards.length === 0}
		<div class="empty-state">
			<div class="empty-state-icon">🂠</div>
			<div class="empty-state-text">No cards in this deck yet. Use Search &amp; add above.</div>
		</div>
	{:else}
		<div
			class:art-view={app.viewMode === 'art'}
			style="--sticky-top: {headerHeight + toolbarHeight}px; {app.viewMode === 'art' ? artZoomStyle() : ''}"
		>
			<!-- svelte-ignore a11y_no_static_element_interactions -->
			<div
				class="deck-boards"
				bind:this={boardsEl}
				onpointerdown={startMarquee}
				onclickcapture={selectionClick}
			>
				{#each boards as board (board)}
					<DeckBoard
						deck={deckId}
						{board}
						cards={sortDeckCards(cardsOn(board), deckSort)}
						highlight={highlightFlags}
						{selected}
						{availability}
						{boards}
						{collections}
						onAdjust={adjust}
						onMove={move}
						onTransfer={transfer}
						onclick={(c) => (detailOpened = c)}
						onhover={(c) => (hoveredKey = deckRowKey(c))}
						activeKey={hovered ? deckRowKey(hovered) : null}
						dragging={dragged}
						{dragGroup}
						selectionSize={selectedCards.length}
						ondragcard={(c) => (dragged = c)}
						ondropcard={dropCards}
					/>
				{/each}
			</div>

			{#if app.viewMode === 'art' && hovered}
				<CardArtPanel card={hovered} onclick={() => (detailOpened = hovered)}>
					{#if hovered.finish}
						<dt>Finish</dt>
						<dd>{finishLabel(hovered.finish, hovered)}</dd>
					{/if}
					{#if boards.length > 1}
						<dt>Board</dt>
						<dd>{hovered.board || '—'}</dd>
					{/if}
					<dt>Have</dt>
					<dd>{hovered.quantity ?? 0}</dd>
					<dt>Want</dt>
					<dd>
						{hovered.wantQuantity ?? 0}
						{#if (hovered.wantQuantity ?? 0) > (hovered.quantity ?? 0)}
							<span class="muted">({(hovered.wantQuantity ?? 0) - (hovered.quantity ?? 0)} to find)</span>
						{/if}
					</dd>
					{#if hoveredAvailability?.copies?.length}
						<dt>Owned in</dt>
						<dd>
							{#each hoveredAvailability.copies as c (c.collection)}
								<div>{c.quantity} in {c.collection}</div>
							{/each}
						</dd>
					{/if}
					{#if hoveredElsewhere.length}
						<dt>In decks</dt>
						<dd>
							{#each hoveredElsewhere as h (h.deck + ':' + h.board + ':' + h.finish)}
								<div>{h.quantity} in {h.deck}{h.location ? ` (${h.location})` : ''}</div>
							{/each}
						</dd>
					{/if}
					{#if hoveredShort > 0}
						<dt>Short</dt>
						<dd>⚠ {hoveredShort} more committed than owned</dd>
					{/if}
				</CardArtPanel>
			{/if}
		</div>
	{/if}
</div>

{#if marquee}
	<div
		class="deck-marquee"
		style="left: {marquee.x}px; top: {marquee.y}px; width: {marquee.w}px; height: {marquee.h}px;"
	></div>
{/if}

{#if searchOpen}
	<SearchModal
		collection={deckId}
		deckBoard={addBoard}
		onclose={() => (searchOpen = false)}
		onAdded={load}
	/>
{/if}

{#if confirmDelete}
	<ConfirmDialog
		title="Delete deck"
		message="Delete '{deckId}' and its card list? The cards stay in whatever collections you own them in; a deck only records what you intended to play."
		confirmLabel="Delete"
		danger
		onconfirm={handleDelete}
		oncancel={() => (confirmDelete = false)}
	/>
{/if}

{#if confirmBoardDelete}
	<ConfirmDialog
		title="Delete board"
		message="Delete '{confirmBoardDelete}' and the {cardsOn(confirmBoardDelete).length} card{cardsOn(confirmBoardDelete).length === 1 ? '' : 's'} on it? The cards stay in whatever collections you own them in."
		confirmLabel="Delete"
		danger
		onconfirm={() => handleDeleteBoard(confirmBoardDelete!)}
		oncancel={() => (confirmBoardDelete = null)}
	/>
{/if}

{#if confirmConvert}
	<ConfirmDialog
		title="Convert to collection"
		message="Turn '{deckId}' into a plain collection? Its boards collapse into one pile and its build state is dropped, since a collection is never assembled. The cards come with it."
		confirmLabel="Convert"
		onconfirm={handleConvert}
		oncancel={() => (confirmConvert = false)}
	/>
{/if}

{#if shareOpen}
	<ShareLinksModal collection={deckId} onclose={() => shareOpen = false} />
{/if}

{#if detailCard}
	<CardDetailModal
		card={detailCard}
		onclose={() => (detailOpened = null)}
		onDeckAdjust={(delta, field) => detailCard && adjust(detailCard, delta, field)}
		deckBoards={boards}
		onDeckMove={(toBoard) => detailCard && moveRow(detailCard, toBoard)}
	/>
{/if}
