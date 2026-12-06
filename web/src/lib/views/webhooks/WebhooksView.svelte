<script lang="ts">
	import type { WebhooksVM } from '$lib/viewmodels/webhooks/WebhooksVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate } from '../drive/driveFormat';
	import WebhookDeliveries from './WebhookDeliveries.svelte';
	import WebhookDialog from './WebhookDialog.svelte';
	import { failingText, filterText, statusText } from './webhooksText';

	/** Settings → Webhooks: subscriptions, their status, create (secret shown once), edit, disable, delete, delivery log. */
	let { vm }: { vm: WebhooksVM } = $props();
	let cancelButton = $state<HTMLButtonElement | null>(null);

	// Moves focus into the delete confirmation when it appears, so keyboard users notice it.
	$effect(() => {
		if (vm.confirming) cancelButton?.focus();
	});

	function onConfirmKeydown(event: KeyboardEvent) {
		if (event.key !== 'Escape') return;
		event.preventDefault();
		vm.cancelDelete();
	}
</script>

<h1>Webhooks</h1>
<p class="intro">Rustdrive signs and sends each matching change to your HTTPS endpoint, retrying for up to 24 hours.</p>
{#if !vm.dialogOpen}
	<ErrorPanel presenter={vm.errors} />
{/if}

{#if vm.canManage}
	<button type="button" onclick={() => vm.openCreate()}>New webhook</button>
{/if}

{#if vm.confirming}
	<div class="confirm" role="alertdialog" aria-label="Delete webhook" tabindex="-1" onkeydown={onConfirmKeydown}>
		<p>Delete the webhook to {vm.confirming.targetUrl}? Pending deliveries are dropped.</p>
		<button type="button" disabled={vm.errors.busy} onclick={() => void vm.confirmDelete()}>Delete</button>
		<button type="button" bind:this={cancelButton} onclick={() => vm.cancelDelete()}>Cancel</button>
	</div>
{/if}

{#if vm.loaded && vm.webhooks.length === 0}
	<p class="empty">You have no webhooks.</p>
{:else if vm.webhooks.length > 0}
	<table class="webhooks">
		<thead>
			<tr>
				<th>Target</th>
				<th>Receives</th>
				<th>Status</th>
				<th>Created</th>
				<th><span class="visually-hidden">Actions</span></th>
			</tr>
		</thead>
		<tbody>
			{#each vm.webhooks as webhook (webhook.id)}
				<tr data-testid="webhook" class:disabled={webhook.status === 'disabled'}>
					<td><code>{webhook.targetUrl}</code></td>
					<td>{filterText(webhook, vm.folderNames)}</td>
					<td>
						{statusText(webhook)}
						{#if failingText(webhook)}<br /><span class="failing">{failingText(webhook)}</span>{/if}
					</td>
					<td>{formatDate(webhook.createdAt)}</td>
					<td class="actions">
						<button type="button" aria-label={`Deliveries of ${webhook.targetUrl}`} onclick={() => void vm.showDeliveries(webhook)}>Deliveries</button>
						{#if vm.canManage}
							<button type="button" aria-label={`Edit ${webhook.targetUrl}`} onclick={() => vm.openEdit(webhook)}>Edit</button>
							{#if webhook.status === 'active'}
								<button type="button" aria-label={`Disable ${webhook.targetUrl}`} onclick={() => void vm.setActive(webhook, false)}>Disable</button>
							{:else}
								<button type="button" aria-label={`Enable ${webhook.targetUrl}`} onclick={() => void vm.setActive(webhook, true)}>Enable</button>
							{/if}
							<button type="button" aria-label={`Delete ${webhook.targetUrl}`} onclick={() => vm.askDelete(webhook)}>Delete</button>
						{/if}
					</td>
				</tr>
			{/each}
		</tbody>
	</table>
{/if}

{#if vm.log}
	<WebhookDeliveries log={vm.log} onClose={() => vm.closeDeliveries()} />
{/if}

{#if vm.dialogOpen}
	<WebhookDialog {vm} />
{/if}

<style>
	.intro,
	.empty {
		color: #555;
	}
	.confirm {
		display: flex;
		gap: 0.5rem;
		align-items: center;
		flex-wrap: wrap;
		border: 1px solid #c62828;
		border-radius: 4px;
		padding: 0.5rem 0.75rem;
		margin: 0.75rem 0;
	}
	.confirm p {
		margin: 0;
		flex-basis: 100%;
	}
	.webhooks {
		width: 100%;
		border-collapse: collapse;
		margin-top: 0.75rem;
	}
	.webhooks th,
	.webhooks td {
		text-align: left;
		padding: 0.25rem 0.5rem;
		border-bottom: 1px solid #eee;
		overflow-wrap: anywhere;
	}
	tr.disabled td {
		color: #777;
	}
	.failing {
		color: #c62828;
	}
	.actions {
		white-space: nowrap;
	}
	.visually-hidden {
		position: absolute;
		width: 1px;
		height: 1px;
		overflow: hidden;
		clip-path: inset(50%);
	}
</style>
