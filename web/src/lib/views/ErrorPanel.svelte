<script lang="ts">
	import type { ErrorPresenterVM } from '$lib/viewmodels/ErrorPresenterVM.svelte';

	interface Props {
		presenter: ErrorPresenterVM;
		/** Defaults to the presenter's own retry (re-running the failed action). */
		onRetry?: () => void;
		onSignIn?: () => void;
	}

	let { presenter, onRetry = () => void presenter.retry(), onSignIn }: Props = $props();
</script>

{#if presenter.error}
	<div class="error-panel" role="alert">
		<p class="error-title">{presenter.error.title}</p>
		{#if presenter.error.signInRequired && onSignIn}
			<button type="button" onclick={onSignIn}>Sign in</button>
		{:else if presenter.error.retryable}
			<button type="button" onclick={onRetry} disabled={!presenter.canRetry}>Retry</button>
			{#if !presenter.retryReady && presenter.error.retryAfterSeconds}
				<p class="error-hint">You can retry in {presenter.error.retryAfterSeconds} seconds.</p>
			{/if}
		{/if}
	</div>
{/if}

<style>
	.error-panel {
		color: var(--color-text);
		border: 1px solid color-mix(in srgb, var(--color-danger) 40%, transparent);
		border-left: 3px solid var(--color-danger);
		border-radius: var(--radius-md);
		padding: 0.75rem 1rem;
		margin: 1rem 0;
		background: var(--color-danger-soft);
	}
	.error-title {
		margin: 0 0 0.5rem;
		font-weight: 600;
		color: var(--color-danger);
	}
	.error-title:last-child {
		margin-bottom: 0;
	}
	.error-hint {
		margin: 0.5rem 0 0;
		font-size: 0.875rem;
	}
</style>
