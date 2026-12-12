<script lang="ts">
	import type { Snippet } from 'svelte';
	import Icon from './Icon.svelte';
	import type { IconName } from './icons';

	/** An empty list: an icon, a one-line title and an optional hint or action. */
	interface Props {
		icon: IconName;
		title: string;
		hint?: string;
		children?: Snippet;
	}

	let { icon, title, hint, children }: Props = $props();
</script>

<div class="empty-state" data-testid="empty-state">
	<span class="art"><Icon name={icon} size={28} /></span>
	<p class="title">{title}</p>
	{#if hint}<p class="hint">{hint}</p>{/if}
	{@render children?.()}
</div>

<style>
	.empty-state {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: var(--space-2);
		padding: var(--space-8) var(--space-4);
		text-align: center;
	}
	.art {
		display: grid;
		place-items: center;
		width: 3.5rem;
		height: 3.5rem;
		margin-bottom: var(--space-2);
		border-radius: 50%;
		color: var(--color-accent);
		background: var(--color-accent-soft);
	}
	.title {
		margin: 0;
		font-size: var(--text-lg);
		font-weight: 600;
	}
	.hint {
		margin: 0;
		max-width: 28rem;
		color: var(--color-text-muted);
	}
</style>
