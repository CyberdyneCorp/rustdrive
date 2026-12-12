<script lang="ts">
	import type { WebhookDeliveriesVM } from '$lib/viewmodels/webhooks/WebhookDeliveriesVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate } from '../drive/driveFormat';
	import { deliveryResultText } from './webhooksText';

	/** One subscription's delivery log, newest first, and replay from a change-feed cursor. */
	interface Props {
		log: WebhookDeliveriesVM;
		onClose: () => void;
	}

	let { log, onClose }: Props = $props();

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		await log.replay();
	}
</script>

<section class="log" aria-label="Delivery log">
	<header>
		<h2>Deliveries to <code>{log.webhook.targetUrl}</code></h2>
		<button type="button" onclick={onClose}>Close</button>
	</header>
	<ErrorPanel presenter={log.errors} />

	{#if log.canReplay}
		{#if log.replayedFrom}
			<p role="status">Replay from {log.replayedFrom} queued.</p>
		{/if}
		<details>
			<summary>Replay from a change-feed cursor</summary>
			<form onsubmit={submit} aria-label="Replay deliveries">
				<label>
					Replay every matching event after cursor
					<input type="text" autocomplete="off" spellcheck="false" bind:value={log.replayFrom} />
				</label>
				<button type="submit" disabled={log.errors.busy || log.replayFrom.trim() === ''}>Replay</button>
			</form>
		</details>
	{/if}

	{#if log.loaded && log.deliveries.length === 0}
		<p class="empty">Nothing delivered yet.</p>
	{:else if log.deliveries.length > 0}
		<table>
			<thead>
				<tr>
					<th>Time</th>
					<th>Event</th>
					<th>Attempt</th>
					<th>Result</th>
					<th>Message ID</th>
					{#if log.canReplay}
						<th aria-label="Actions"></th>
					{/if}
				</tr>
			</thead>
			<tbody>
				{#each log.deliveries as delivery, index (index)}
					<tr data-testid="delivery">
						<td>{formatDate(delivery.at)}</td>
						<td>{delivery.kind}</td>
						<td>{delivery.attempt}</td>
						<td>{deliveryResultText(delivery)}</td>
						<td><code>{delivery.webhookId}</code></td>
						{#if log.canReplay}
							<td>
								{#if log.canReplayFrom(delivery)}
									<button
										type="button"
										aria-label={`Replay from ${delivery.kind} ${delivery.webhookId}`}
										disabled={log.errors.busy}
										onclick={() => void log.replayFromDelivery(delivery)}>Replay from here</button
									>
								{/if}
							</td>
						{/if}
					</tr>
				{/each}
			</tbody>
		</table>
		{#if log.nextPageToken}
			<button type="button" disabled={log.errors.busy} onclick={() => void log.loadMore()}>Older deliveries</button>
		{/if}
	{/if}
</section>

<style>
	.log {
		border-top: 1px solid var(--color-border);
		margin-top: 1rem;
		padding-top: 0.5rem;
	}
	header {
		display: flex;
		justify-content: space-between;
		align-items: center;
		gap: 1rem;
	}
	h2 {
		font-size: 1.125rem;
		overflow-wrap: anywhere;
	}
	form {
		display: flex;
		gap: 0.5rem;
		align-items: flex-end;
		flex-wrap: wrap;
	}
	label {
		display: flex;
		flex-direction: column;
	}
	.empty {
		color: var(--color-text-muted);
	}
	table {
		width: 100%;
		border-collapse: collapse;
		margin: 0.75rem 0;
	}
	th,
	td {
		text-align: left;
		padding: 0.25rem 0.5rem;
		border-bottom: 1px solid var(--color-border);
		overflow-wrap: anywhere;
	}
</style>
