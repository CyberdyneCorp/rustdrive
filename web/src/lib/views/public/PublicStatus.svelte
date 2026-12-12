<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { PublicScope } from '$lib/api/public';
	import { presentPublicFailure } from '$lib/api/publicErrors';
	import type { ErrorPresenterVM } from '$lib/viewmodels/ErrorPresenterVM.svelte';

	interface Props {
		scope: PublicScope;
		/** Ran the page's load; its error decides which failure is shown. */
		presenter: ErrorPresenterVM;
		/** True once the page's data arrived. */
		ready: boolean;
		children: Snippet;
	}

	let { scope, presenter, ready, children }: Props = $props();

	const failure = $derived(presenter.error ? presentPublicFailure(scope, presenter.error) : null);
</script>

{#if failure}
	<section class="public-failure" role="alert" data-kind={failure.kind}>
		<p class="failure-title">{failure.title}</p>
		{#if failure.retryable}
			<button type="button" onclick={() => void presenter.retry()} disabled={!presenter.canRetry}>Try again</button>
			{#if !presenter.retryReady && failure.retryAfterSeconds}
				<p class="failure-hint">You can try again in {failure.retryAfterSeconds} seconds.</p>
			{/if}
		{/if}
	</section>
{:else if ready}
	{@render children()}
{:else}
	<p role="status">Loading…</p>
{/if}

<style>
	.public-failure {
		border: 1px solid var(--color-danger);
		border-radius: var(--radius-md);
		padding: 0.75rem 1rem;
		margin: 1rem 0;
		background: var(--color-danger-soft);
	}
	.failure-title {
		margin: 0 0 0.5rem;
		font-weight: 600;
	}
	.failure-hint {
		margin: 0.5rem 0 0;
		font-size: 0.875rem;
	}
</style>
