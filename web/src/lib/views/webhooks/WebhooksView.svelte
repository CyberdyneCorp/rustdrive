<script lang="ts">
	import type { WebhooksVM } from '$lib/viewmodels/webhooks/WebhooksVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate } from '../drive/driveFormat';
	import WebhookDeliveries from './WebhookDeliveries.svelte';
	import WebhookDialog from './WebhookDialog.svelte';
	import { failingText, filterText, statusText } from './webhooksText';
	import Badge from '../ui/Badge.svelte';
	import Button from '../ui/Button.svelte';
	import EmptyState from '../ui/EmptyState.svelte';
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

<header class="page-header">
	<div>
		<h1>Webhooks</h1>
		<p class="intro">Rustdrive signs and sends each matching change to your HTTPS endpoint, retrying for up to 24 hours.</p>
	</div>
	{#if vm.canManage}
		<Button variant="primary" icon="plus" onclick={() => vm.openCreate()}>New webhook</Button>
	{/if}
</header>
{#if !vm.dialogOpen}
	<ErrorPanel presenter={vm.errors} />
{/if}
{#if vm.confirming}
	<div class="confirm callout callout-danger" role="alertdialog" aria-label="Delete webhook" tabindex="-1" onkeydown={onConfirmKeydown}>
		<p>Delete the webhook to {vm.confirming.targetUrl}? Pending deliveries are dropped.</p>
		<button type="button" class="button-danger" disabled={vm.errors.busy} onclick={() => void vm.confirmDelete()}>Delete</button>
		<button type="button" bind:this={cancelButton} onclick={() => vm.cancelDelete()}>Cancel</button>
	</div>
{/if}

{#if vm.loaded && vm.webhooks.length === 0}
	<div class="table-card">
		<EmptyState icon="webhooks" title="You have no webhooks." hint="A webhook sends signed change events to your HTTPS endpoint." />
	</div>
{:else if vm.webhooks.length > 0}
	<div class="table-card">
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
						<Badge tone={webhook.status === 'active' ? 'success' : 'neutral'}>{statusText(webhook)}</Badge>
						{#if failingText(webhook)}<br /><span class="failing">{failingText(webhook)}</span>{/if}
					</td>
					<td>{formatDate(webhook.createdAt)}</td>
					<td class="actions">
						<button type="button" class="button-sm" aria-label={`Deliveries of ${webhook.targetUrl}`} onclick={() => void vm.showDeliveries(webhook)}>Deliveries</button>
						{#if vm.canManage}
							<button type="button" class="button-sm" aria-label={`Edit ${webhook.targetUrl}`} onclick={() => vm.openEdit(webhook)}>Edit</button>
							{#if webhook.status === 'active'}
								<button type="button" class="button-sm" aria-label={`Disable ${webhook.targetUrl}`} onclick={() => void vm.setActive(webhook, false)}>Disable</button>
							{:else}
								<button type="button" class="button-sm" aria-label={`Enable ${webhook.targetUrl}`} onclick={() => void vm.setActive(webhook, true)}>Enable</button>
							{/if}
							<button type="button" class="button-sm button-danger" aria-label={`Delete ${webhook.targetUrl}`} onclick={() => vm.askDelete(webhook)}>Delete</button>
						{/if}
					</td>
				</tr>
			{/each}
		</tbody>
	</table>
	</div>
{/if}

{#if vm.log}
	<WebhookDeliveries log={vm.log} onClose={() => vm.closeDeliveries()} />
{/if}

{#if vm.dialogOpen}
	<WebhookDialog {vm} />
{/if}

<style>
	.intro {
		color: var(--color-text-muted);
	}
	tr.disabled td {
		color: var(--color-text-muted);
	}
	.failing {
		color: var(--color-danger);
	}
	.actions {
		white-space: nowrap;
	}
</style>
