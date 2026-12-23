<script lang="ts">
	import Icon from './Icon.svelte';
	import type { IconName } from './icons';
	import MenuList, { type MenuItem } from './MenuList.svelte';

	/**
	 * An actions menu (visual-refresh V2): an icon button with aria-haspopup="menu" that opens a
	 * MenuList below it. Closing the menu with Escape gives the focus back to the button.
	 */
	interface Props {
		/** The button's accessible name and tooltip ("More actions for a.txt"). */
		label: string;
		items: MenuItem[];
		icon?: IconName;
	}

	let { label, items, icon = 'more' }: Props = $props();

	/** The item to focus first, while the menu is open. */
	let openAt = $state<number | null>(null);
	let button = $state<HTMLButtonElement | null>(null);
	const open = $derived(openAt !== null);
	const menuId = $props.id();

	function hide(restoreFocus: boolean) {
		openAt = null;
		if (restoreFocus) button?.focus({ preventScroll: true });
	}

	function onkeydown(event: KeyboardEvent) {
		if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
		event.preventDefault();
		openAt = event.key === 'ArrowDown' ? 0 : -1;
	}
</script>

<div class="menu">
	<button
		bind:this={button}
		type="button"
		class="trigger"
		aria-label={label}
		title={label}
		aria-haspopup="menu"
		aria-expanded={open}
		aria-controls={open ? menuId : undefined}
		onclick={() => (openAt = open ? null : 0)}
		{onkeydown}
	>
		<Icon name={icon} />
	</button>
	{#if openAt !== null && button}
		<MenuList
			id={menuId}
			{label}
			{items}
			anchor={button.getBoundingClientRect()}
			align="end"
			gap={4}
			start={openAt}
			owner={button}
			onClose={hide}
		/>
	{/if}
</div>

<style>
	.menu {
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
</style>
