<script lang="ts" module>
	import type { IconName } from './icons';

	export interface MenuItem {
		/** The visible text. */
		label: string;
		/** The accessible name when it must say more than the text ("Labels of a.txt"). */
		name?: string;
		icon?: IconName;
		danger?: boolean;
		onSelect: () => void;
	}
</script>

<script lang="ts">
	import { tick } from 'svelte';
	import Icon from './Icon.svelte';
	import { menuKeyAction } from './menuKeys';

	/**
	 * An actions menu (visual-refresh V2): an icon button with aria-haspopup="menu" that opens a
	 * list of menuitems. Arrows, Home and End move; Escape closes and gives focus back to the
	 * button; Tab and a click outside close it.
	 */
	interface Props {
		/** The button's accessible name and tooltip ("More actions for a.txt"). */
		label: string;
		items: MenuItem[];
		icon?: IconName;
	}

	let { label, items, icon = 'more' }: Props = $props();

	let open = $state(false);
	let root = $state<HTMLElement | null>(null);
	let button = $state<HTMLButtonElement | null>(null);
	let list = $state<HTMLElement | null>(null);
	const menuId = $props.id();

	function entries(): HTMLElement[] {
		return [...(list?.querySelectorAll<HTMLElement>('[role="menuitem"]') ?? [])];
	}

	function focusAt(index: number) {
		const all = entries();
		all.at(((index % all.length) + all.length) % all.length)?.focus();
	}

	async function show(index: number) {
		open = true;
		await tick();
		focusAt(index);
	}

	function hide(restoreFocus: boolean) {
		open = false;
		if (restoreFocus) button?.focus();
	}

	function choose(item: MenuItem) {
		hide(true);
		item.onSelect();
	}

	function onMenuKeydown(event: KeyboardEvent) {
		const current = entries().indexOf(event.target as HTMLElement);
		const action = menuKeyAction(event.key, current, entries().length);
		if (!action) return;
		if (action.kind === 'close') {
			if (action.restoreFocus) {
				// Escape closes only the menu, not a dialog around it.
				event.preventDefault();
				event.stopPropagation();
			}
			hide(action.restoreFocus);
			return;
		}
		event.preventDefault();
		focusAt(action.index);
	}

	function onButtonKeydown(event: KeyboardEvent) {
		if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
		event.preventDefault();
		void show(event.key === 'ArrowDown' ? 0 : -1);
	}

	// A click outside closes the menu; the listener exists only while the menu is open.
	$effect(() => {
		if (!open) return;
		const onPointerDown = (event: PointerEvent) => {
			if (root && !root.contains(event.target as Node)) hide(false);
		};
		window.addEventListener('pointerdown', onPointerDown);
		return () => window.removeEventListener('pointerdown', onPointerDown);
	});
</script>

<div class="menu" bind:this={root}>
	<button
		bind:this={button}
		type="button"
		class="trigger"
		aria-label={label}
		title={label}
		aria-haspopup="menu"
		aria-expanded={open}
		aria-controls={open ? menuId : undefined}
		onclick={() => (open ? hide(false) : void show(0))}
		onkeydown={onButtonKeydown}
	>
		<Icon name={icon} />
	</button>
	{#if open}
		<ul bind:this={list} id={menuId} class="items" role="menu" aria-label={label} tabindex="-1" onkeydown={onMenuKeydown}>
			{#each items as item (item.name ?? item.label)}
				<li role="none">
					<button type="button" role="menuitem" tabindex="-1" class:danger={item.danger} aria-label={item.name} onclick={() => choose(item)}>
						{#if item.icon}<Icon name={item.icon} size={16} />{/if}
						<span>{item.label}</span>
					</button>
				</li>
			{/each}
		</ul>
	{/if}
</div>

<style>
	.menu {
		position: relative;
		display: inline-flex;
	}
	.trigger {
		width: var(--control-height);
		padding: 0;
		color: var(--color-text-muted);
		background: transparent;
		border-color: transparent;
		box-shadow: none;
	}
	.trigger:hover,
	.trigger[aria-expanded='true'] {
		color: var(--color-text);
		background: var(--color-hover);
	}
	.items {
		position: absolute;
		top: calc(100% + var(--space-1));
		right: 0;
		z-index: 30;
		min-width: 12rem;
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
	.danger,
	.danger :global(.icon) {
		color: var(--color-danger);
	}
	@keyframes pop {
		from {
			opacity: 0;
			transform: translateY(-0.25rem);
		}
	}
</style>
