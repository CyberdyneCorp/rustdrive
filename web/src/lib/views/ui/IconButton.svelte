<script lang="ts">
	import type { HTMLButtonAttributes } from 'svelte/elements';
	import Icon from './Icon.svelte';
	import type { IconName } from './icons';

	/**
	 * A button that shows only an icon. `label` is required: it is the accessible name and the
	 * tooltip, so every icon-only action keeps a name (visual-refresh V3).
	 */
	interface Props extends Omit<HTMLButtonAttributes, 'aria-label' | 'title'> {
		label: string;
		icon: IconName;
		/** Fills the icon (a set star). */
		filled?: boolean;
		size?: 'sm' | 'md';
	}

	let { label, icon, filled = false, size = 'md', type = 'button', class: className, ...rest }: Props = $props();
</script>

<button {type} class={['icon-button', size, className]} aria-label={label} title={label} {...rest}>
	<Icon name={icon} {filled} size={size === 'sm' ? 16 : 18} />
</button>

<style>
	.icon-button {
		width: var(--control-height);
		min-height: var(--control-height);
		padding: 0;
		color: var(--color-text-muted);
		background: transparent;
		border-color: transparent;
		box-shadow: none;
	}
	.icon-button.sm {
		width: 1.875rem;
		min-height: 1.875rem;
	}
	.icon-button:hover:not(:disabled) {
		color: var(--color-text);
		background: var(--color-hover);
	}
	.icon-button[aria-pressed='true'] {
		color: var(--color-accent);
		background: var(--color-selected);
		border-color: transparent;
	}
</style>
