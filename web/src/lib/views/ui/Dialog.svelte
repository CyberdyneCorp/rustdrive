<script lang="ts">
	import type { Snippet } from 'svelte';
	import IconButton from './IconButton.svelte';
	import { modalDialog } from './modalDialog';

	/**
	 * A modal card (visual-refresh V2): the native `<dialog>` opened with showModal(), labelled by
	 * its title, closed with Escape or the Close button. The owner unmounts it to close it.
	 */
	interface Props {
		title: string;
		onClose: () => void;
		/** A line under the title. */
		description?: string;
		children: Snippet;
	}

	let { title, onClose, description, children }: Props = $props();
	const titleId = $props.id();
</script>

<dialog class="dialog" aria-labelledby={titleId} aria-modal="true" use:modalDialog={onClose}>
	<header>
		<div class="heading">
			<h2 id={titleId}>{title}</h2>
			{#if description}<p class="description">{description}</p>{/if}
		</div>
		<IconButton label="Close" icon="close" onclick={onClose} />
	</header>
	<div class="body">
		{@render children()}
	</div>
</dialog>

<style>
	.dialog {
		width: min(42rem, calc(100vw - 2 * var(--space-4)));
		max-height: calc(100dvh - 2 * var(--space-7));
		margin: var(--space-8) auto auto;
		padding: 0;
		color: var(--color-text);
		background: var(--color-surface-raised);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
		box-shadow: var(--shadow-md);
		overflow: auto;
		animation: enter var(--duration) ease-out;
	}
	.dialog::backdrop {
		background: var(--color-overlay);
	}
	header {
		position: sticky;
		top: 0;
		z-index: 1;
		display: flex;
		justify-content: space-between;
		align-items: flex-start;
		gap: var(--space-4);
		padding: var(--space-4) var(--space-4) var(--space-3) var(--space-6);
		background: var(--color-surface-raised);
		border-bottom: 1px solid var(--color-border);
	}
	.heading {
		min-width: 0;
		padding-top: var(--space-1);
	}
	h2 {
		margin: 0;
		font-size: var(--text-lg);
		overflow-wrap: anywhere;
	}
	.description {
		margin: var(--space-1) 0 0;
		color: var(--color-text-muted);
	}
	.body {
		padding: var(--space-4) var(--space-6) var(--space-6);
	}
	.body :global(h3) {
		margin: var(--space-6) 0 var(--space-3);
		padding-top: var(--space-4);
		font-size: var(--text-xs);
		font-weight: 650;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		color: var(--color-text-muted);
		border-top: 1px solid var(--color-border);
	}
	@keyframes enter {
		from {
			opacity: 0;
			transform: translateY(0.5rem) scale(0.98);
		}
	}
	@media (max-width: 600px) {
		.dialog {
			margin-top: var(--space-4);
		}
		header,
		.body {
			padding-left: var(--space-4);
			padding-right: var(--space-4);
		}
	}
</style>
