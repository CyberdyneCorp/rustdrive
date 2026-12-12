<script lang="ts">
	import type { Snippet } from 'svelte';

	/**
	 * A small soft pill: a status in one of the theme's tones, or a label in its own `color`
	 * (set through the CSSOM with style:, which the CSP allows; no inline style attribute).
	 */
	interface Props {
		tone?: 'neutral' | 'accent' | 'success' | 'warning' | 'danger';
		/** A label's #rrggbb color; overrides `tone`. */
		color?: string;
		children: Snippet;
	}

	let { tone = 'neutral', color, children }: Props = $props();
</script>

<span class={['badge', color ? 'custom' : tone]} style:--badge-color={color}>
	{#if color}<span class="dot"></span>{/if}
	{@render children()}
</span>

<style>
	.badge {
		--badge-color: var(--color-text-muted);
		display: inline-flex;
		align-items: center;
		gap: 0.375rem;
		max-width: 100%;
		padding: 0.0625rem 0.5rem;
		border-radius: var(--radius-full);
		font-size: var(--text-xs);
		font-weight: 600;
		line-height: 1.5;
		white-space: nowrap;
		color: color-mix(in srgb, var(--badge-color) 78%, var(--color-text));
		background: color-mix(in srgb, var(--badge-color) 14%, var(--color-surface));
		border: 1px solid color-mix(in srgb, var(--badge-color) 24%, transparent);
	}
	.accent {
		--badge-color: var(--color-accent);
	}
	.success {
		--badge-color: var(--color-success);
	}
	.warning {
		--badge-color: var(--color-warning);
	}
	.danger {
		--badge-color: var(--color-danger);
	}
	.dot {
		width: 0.5rem;
		height: 0.5rem;
		border-radius: 50%;
		background: var(--badge-color);
	}
</style>
