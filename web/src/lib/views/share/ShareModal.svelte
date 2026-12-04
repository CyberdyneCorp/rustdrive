<script lang="ts">
	import type { Snippet } from 'svelte';
	import { modalDialog } from './modalDialog';

	/** The frame of the sharing dialogs: a labelled modal that keeps focus inside until closed. */
	interface Props {
		title: string;
		onClose: () => void;
		children: Snippet;
	}

	let { title, onClose, children }: Props = $props();
	const titleId = $props.id();
</script>

<div class="backdrop">
	<div class="dialog" role="dialog" aria-modal="true" aria-labelledby={titleId} tabindex="-1" use:modalDialog={onClose}>
		<header>
			<h2 id={titleId}>{title}</h2>
			<button type="button" onclick={onClose}>Close</button>
		</header>
		{@render children()}
	</div>
</div>

<style>
	.backdrop {
		position: fixed;
		inset: 0;
		background: rgb(0 0 0 / 35%);
		display: flex;
		align-items: flex-start;
		justify-content: center;
		overflow-y: auto;
		padding: 2rem 1rem;
		z-index: 10;
	}
	.dialog {
		background: #fff;
		border-radius: 8px;
		padding: 1rem 1.25rem;
		width: min(42rem, 100%);
		box-shadow: 0 8px 24px rgb(0 0 0 / 20%);
	}
	header {
		display: flex;
		justify-content: space-between;
		align-items: center;
		gap: 1rem;
	}
	h2 {
		font-size: 1.125rem;
		margin: 0;
		overflow-wrap: anywhere;
	}
</style>
