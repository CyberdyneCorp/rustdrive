<script lang="ts">
	import type { HookRunResult } from '$lib/models/hooks/types';
	import { logLevel, OUTCOME_LABELS } from './hooksText';

	/** What one test run decided and would write: verdict, reason, metadata, labels, logs, fuel, duration. */
	interface Props {
		title: string;
		result: HookRunResult;
	}

	let { title, result }: Props = $props();
</script>

<section aria-label={title}>
	<h3>{title}: {OUTCOME_LABELS[result.outcome]}</h3>
	<dl>
		{#if result.reason}
			<dt>Reason</dt>
			<dd data-testid="run-reason">{result.reason}</dd>
		{/if}
		{#if result.error}
			<dt>Error</dt>
			<dd>{result.error}</dd>
		{/if}
		<dt>Fuel</dt>
		<dd>{result.fuel}</dd>
		<dt>Duration</dt>
		<dd>{result.durationMs} ms</dd>
		<dt>Labels</dt>
		<dd>{result.labels.length ? result.labels.join(', ') : 'None'}</dd>
		<dt>Annotations</dt>
		<dd>{result.annotations.length}</dd>
	</dl>
	{#if result.metadata}
		<h4>Metadata</h4>
		<pre data-testid="run-metadata">{JSON.stringify(result.metadata, null, 2)}</pre>
	{/if}
	{#if result.logs.length}
		<h4>Logs</h4>
		<pre data-testid="run-logs">{result.logs.map((line) => `[${logLevel(line.level)}] ${line.message}`).join('\n')}</pre>
	{/if}
</section>

<style>
	h3 {
		font-size: 1rem;
		margin: 0 0 0.5rem;
	}
	h4 {
		font-size: 0.875rem;
		margin: 0.5rem 0 0.25rem;
	}
	dl {
		display: grid;
		grid-template-columns: max-content 1fr;
		gap: 0.125rem 0.75rem;
		margin: 0;
	}
	dd {
		margin: 0;
		overflow-wrap: anywhere;
	}
	pre {
		background: var(--color-surface-muted);
		padding: 0.5rem;
		overflow-x: auto;
		margin: 0;
		white-space: pre-wrap;
	}
</style>
