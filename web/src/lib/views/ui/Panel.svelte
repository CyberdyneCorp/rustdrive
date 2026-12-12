<script lang="ts">
	import type { Snippet } from 'svelte';
	import IconButton from './IconButton.svelte';
	import type { IconName } from './icons';
	import Icon from './Icon.svelte';

	/** A side card with a heading and an optional Close button: versions, labels, storage. */
	interface Props {
		/** The landmark's accessible name. */
		label: string;
		title: string;
		/** A second line under the title, such as the file's name. */
		subtitle?: string;
		icon?: IconName;
		/** `aside` (complementary) next to a list, `section` (region) inside a page. */
		as?: 'aside' | 'section';
		onClose?: () => void;
		children: Snippet;
	}

	let { label, title, subtitle, icon, as = 'aside', onClose, children }: Props = $props();
</script>

<svelte:element this={as} class="panel" aria-label={label}>
	<header>
		{#if icon}<span class="badge-icon"><Icon name={icon} size={16} /></span>{/if}
		<div class="heading">
			<h2>{title}</h2>
			{#if subtitle}<p class="subtitle">{subtitle}</p>{/if}
		</div>
		{#if onClose}<IconButton label="Close" icon="close" size="sm" onclick={onClose} />{/if}
	</header>
	<div class="body">{@render children()}</div>
</svelte:element>

<style>
	.panel {
		background: var(--color-surface);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
		box-shadow: var(--shadow-sm);
		min-width: 0;
	}
	header {
		display: flex;
		align-items: flex-start;
		gap: var(--space-3);
		padding: var(--space-3) var(--space-3) var(--space-3) var(--space-4);
		border-bottom: 1px solid var(--color-border);
	}
	.badge-icon {
		display: grid;
		place-items: center;
		flex: none;
		width: 2rem;
		height: 2rem;
		border-radius: var(--radius-md);
		color: var(--color-accent);
		background: var(--color-accent-soft);
	}
	.heading {
		flex: 1;
		min-width: 0;
		align-self: center;
	}
	h2 {
		margin: 0;
		font-size: var(--text-md);
		overflow-wrap: anywhere;
	}
	.subtitle {
		margin: 0;
		font-size: var(--text-sm);
		color: var(--color-text-muted);
		overflow-wrap: anywhere;
	}
	.body {
		padding: var(--space-3) var(--space-4) var(--space-4);
	}
</style>
