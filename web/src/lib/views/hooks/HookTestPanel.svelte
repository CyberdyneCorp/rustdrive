<script lang="ts">
	import type { HookComponent } from '$lib/models/hooks/types';
	import type { HooksAdminVM } from '$lib/viewmodels/hooks/HooksAdminVM.svelte';
	import { formatDate } from '../drive/driveFormat';
	import HookRunResultView from './HookRunResultView.svelte';
	import { OUTCOME_LABELS, TRIGGER_LABELS } from './hooksText';

	/** The selected component version: test it on a sample file (nothing is committed) and see its runs. */
	interface Props {
		vm: HooksAdminVM;
		component: HookComponent;
	}

	let { vm, component }: Props = $props();

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		await vm.test();
	}
</script>

<section class="panel" aria-label={`${component.name} v${component.version}`}>
	<header>
		<h2>{component.name} v{component.version}</h2>
		<button type="button" onclick={() => vm.closeSelected()}>Close</button>
	</header>

	<form onsubmit={submit} aria-label="Test on a sample">
		<label>
			Sample file
			<input type="file" onchange={(event) => (vm.sample = event.currentTarget.files?.[0] ?? null)} />
		</label>
		<button type="submit" disabled={vm.errors.busy || !vm.sample}>Run test</button>
	</form>

	{#if vm.testResult}
		<div class="result" data-testid="test-result">
			<HookRunResultView title="Before commit" result={vm.testResult.preCommit} />
			{#if vm.testResult.postCommit}
				<HookRunResultView title="After commit" result={vm.testResult.postCommit} />
			{/if}
		</div>
	{/if}

	<h3>Runs</h3>
	{#if vm.runs.length === 0}
		<p class="empty">No runs yet.</p>
	{:else}
		<table>
			<thead>
				<tr>
					<th>Time</th>
					<th>Trigger</th>
					<th>Outcome</th>
					<th>Reason or error</th>
					<th>Fuel</th>
					<th>Duration</th>
				</tr>
			</thead>
			<tbody>
				{#each vm.runs as run (run.id)}
					<tr data-testid="hook-run">
						<td>{formatDate(run.at)}</td>
						<td>{TRIGGER_LABELS[run.trigger]}</td>
						<td>{OUTCOME_LABELS[run.outcome]}</td>
						<td>{run.reason ?? run.error ?? ''}</td>
						<td>{run.fuel}</td>
						<td>{run.durationMs} ms</td>
					</tr>
				{/each}
			</tbody>
		</table>
	{/if}
</section>

<style>
	.panel {
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
		padding: 0.5rem 1rem;
		margin: 1rem 0;
	}
	header {
		display: flex;
		justify-content: space-between;
		align-items: center;
	}
	form {
		display: flex;
		gap: 0.75rem;
		align-items: flex-end;
		flex-wrap: wrap;
	}
	label {
		display: flex;
		flex-direction: column;
	}
	.result {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(16rem, 1fr));
		gap: 1rem;
		margin: 0.75rem 0;
	}
	.empty {
		color: var(--color-text-muted);
	}
	table {
		width: 100%;
		border-collapse: collapse;
	}
	th,
	td {
		text-align: left;
		padding: 0.25rem 0.5rem;
		border-bottom: 1px solid var(--color-border);
		overflow-wrap: anywhere;
	}
</style>
