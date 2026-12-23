<script lang="ts" module>
	import type { IconName } from './icons';

	/** The keys that do the same as an entry. */
	export interface MenuKeys {
		/** As people read them: "Cmd+Backspace". */
		text: string;
		/** For `aria-keyshortcuts`: "Meta+Backspace". */
		aria: string;
	}

	export interface MenuItem {
		/** The visible text. */
		label: string;
		/** The accessible name when it must say more than the text ("Labels of a.txt"). */
		name?: string;
		icon?: IconName;
		danger?: boolean;
		keys?: MenuKeys;
		onSelect: () => void;
	}
</script>

<script lang="ts">
	import { onMount } from 'svelte';
	import Icon from './Icon.svelte';
	import { menuKeyAction } from './menuKeys';
	import { placeMenu, type Anchor } from './menuPlacement';

	/**
	 * An open menu (visual-refresh V2) at a button or a point, kept inside the window. It takes the
	 * focus when it opens. Arrows, Home and End move; Escape closes it and gives the focus back; Tab,
	 * a click outside, scrolling and resizing the window close it. The owner unmounts it to close it.
	 */
	interface Props {
		label: string;
		items: MenuItem[];
		anchor: Anchor;
		id?: string;
		/** Which edges line up with the anchor: the left ones, or the right ones. */
		align?: 'start' | 'end';
		gap?: number;
		/** The item focused at first; -1 is the last one. */
		start?: number;
		/** An element whose clicks are not "outside", such as the button that toggles the menu. */
		owner?: HTMLElement | null;
		onClose: (restoreFocus: boolean) => void;
	}

	let { label, items, anchor, id, align = 'start', gap = 0, start = 0, owner = null, onClose }: Props = $props();

	let list: HTMLElement;

	function entries(): HTMLElement[] {
		return [...list.querySelectorAll<HTMLElement>('[role="menuitem"]')];
	}

	onMount(() => {
		const size = { width: list.offsetWidth, height: list.offsetHeight };
		const { left, top } = placeMenu(anchor, size, { width: window.innerWidth, height: window.innerHeight }, align, gap);
		// Set from script: the CSP allows no style attribute in markup.
		list.style.left = `${left}px`;
		list.style.top = `${top}px`;
		entries().at(start)?.focus();
	});

	function isInside(event: Event): boolean {
		return event.target instanceof Node && (list.contains(event.target) || !!owner?.contains(event.target));
	}

	onMount(() => {
		const onPointerDown = (event: PointerEvent) => !isInside(event) && onClose(false);
		const onScroll = (event: Event) => !isInside(event) && onClose(true);
		const onResize = () => onClose(true);
		window.addEventListener('pointerdown', onPointerDown);
		window.addEventListener('scroll', onScroll, true);
		window.addEventListener('resize', onResize);
		return () => {
			window.removeEventListener('pointerdown', onPointerDown);
			window.removeEventListener('scroll', onScroll, true);
			window.removeEventListener('resize', onResize);
		};
	});

	function choose(item: MenuItem) {
		onClose(true);
		item.onSelect();
	}

	function onkeydown(event: KeyboardEvent) {
		const all = entries();
		const action = menuKeyAction(event.key, all.indexOf(event.target as HTMLElement), all.length);
		if (!action) return;
		if (action.kind === 'close') {
			if (action.restoreFocus) {
				// Escape closes only the menu, not a dialog around it.
				event.preventDefault();
				event.stopPropagation();
			}
			onClose(action.restoreFocus);
			return;
		}
		event.preventDefault();
		all[action.index]?.focus();
	}
</script>

<ul bind:this={list} {id} class="items" role="menu" aria-label={label} tabindex="-1" {onkeydown} oncontextmenu={(event) => event.preventDefault()}>
	{#each items as item (item.name ?? item.label)}
		<li role="none">
			<button type="button" role="menuitem" tabindex="-1" class:danger={item.danger} aria-label={item.name} aria-keyshortcuts={item.keys?.aria} onclick={() => choose(item)}>
				{#if item.icon}<Icon name={item.icon} size={16} />{/if}
				<span>{item.label}</span>
				{#if item.keys}<kbd aria-hidden="true">{item.keys.text}</kbd>{/if}
			</button>
		</li>
	{/each}
</ul>

<style>
	.items {
		position: fixed;
		z-index: 60;
		min-width: 12rem;
		max-height: calc(100dvh - 2 * var(--space-2));
		overflow-y: auto;
		margin: 0;
		padding: var(--space-1);
		list-style: none;
		background: var(--color-surface-raised);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
		box-shadow: var(--shadow-md);
		animation: pop var(--duration) ease-out;
	}
	.items:focus {
		outline: none;
	}
	[role='menuitem'] {
		width: 100%;
		justify-content: flex-start;
		min-height: 2rem;
		padding: 0 var(--space-3);
		font-weight: 500;
		color: var(--color-text);
		background: transparent;
		border: none;
		border-radius: var(--radius-sm);
		box-shadow: none;
	}
	[role='menuitem'] :global(.icon) {
		color: var(--color-text-muted);
	}
	[role='menuitem']:hover,
	[role='menuitem']:focus-visible {
		background: var(--color-hover);
		outline: none;
	}
	[role='menuitem']:focus-visible {
		box-shadow: inset 0 0 0 2px var(--color-focus-ring);
	}
	[role='menuitem'].danger,
	[role='menuitem'].danger :global(.icon) {
		color: var(--color-danger);
	}
	kbd {
		margin-left: auto;
		padding-left: var(--space-4);
		font-family: inherit;
		font-size: var(--text-sm);
		font-weight: 400;
		color: var(--color-text-muted);
	}
	@keyframes pop {
		from {
			opacity: 0;
			transform: translateY(-0.25rem);
		}
	}
</style>
