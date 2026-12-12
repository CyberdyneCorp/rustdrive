<script lang="ts">
	import type { AccessKeysVM } from '$lib/viewmodels/accessKeys/AccessKeysVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate } from '../drive/driveFormat';
	import { expiryText, KIND_LABELS, lastUsedText, scopeText } from './accessKeysText';
	import CreateAccessKeyDialog from './CreateAccessKeyDialog.svelte';
	import Button from '../ui/Button.svelte';
	import EmptyState from '../ui/EmptyState.svelte';

	/** Settings → Access keys: the caller's credentials, create (secret shown once) and revoke. */
	let { vm }: { vm: AccessKeysVM } = $props();
	let cancelButton = $state<HTMLButtonElement | null>(null);

	// Moves focus into the revoke confirmation when it appears, so keyboard users notice it.
	$effect(() => {
		if (vm.confirming) cancelButton?.focus();
	});

	function onConfirmKeydown(event: KeyboardEvent) {
		if (event.key !== 'Escape') return;
		event.preventDefault();
		vm.cancelRevoke();
	}
</script>

<header class="page-header">
	<div>
		<h1>Access keys</h1>
		<p class="intro">S3 access keys and WebDAV app passwords let other apps reach your files as you. Revoke any you no longer use.</p>
	</div>
	{#if vm.canCreate}
		<Button variant="primary" icon="plus" onclick={() => vm.openCreate()}>New credential</Button>
	{/if}
</header>
{#if !vm.dialogOpen}
	<ErrorPanel presenter={vm.errors} />
{/if}

{#if vm.confirming}
	<div class="confirm callout callout-danger" role="alertdialog" aria-label="Revoke credential" tabindex="-1" onkeydown={onConfirmKeydown}>
		<p>Revoke “{vm.confirming.label}”? Apps using it stop working at once.</p>
		<button type="button" class="button-danger" disabled={vm.errors.busy} onclick={() => void vm.confirmRevoke()}>Revoke</button>
		<button type="button" bind:this={cancelButton} onclick={() => vm.cancelRevoke()}>Cancel</button>
	</div>
{/if}

{#if vm.loaded && vm.keys.length === 0}
	<div class="table-card">
		<EmptyState icon="key" title="You have no access keys or app passwords." hint="Create one to reach your files from aws-cli, rclone or a WebDAV client." />
	</div>
{:else if vm.keys.length > 0}
	<div class="table-card">
	<table class="keys">
		<thead>
			<tr>
				<th>Label</th>
				<th>Kind</th>
				<th>Key ID</th>
				<th>Scope</th>
				<th>Created</th>
				<th>Expires</th>
				<th>Last used</th>
				<th><span class="visually-hidden">Actions</span></th>
			</tr>
		</thead>
		<tbody>
			{#each vm.keys as key (key.id)}
				<tr data-testid="access-key">
					<td>{key.label}</td>
					<td>{KIND_LABELS[key.kind]}</td>
					<td><code>{key.id}</code></td>
					<td>{scopeText(key, vm.rootNames)}</td>
					<td>{formatDate(key.createdAt)}</td>
					<td>{expiryText(key)}</td>
					<td>{lastUsedText(key)}</td>
					<td class="end"><button type="button" class="button-sm button-danger" aria-label={`Revoke ${key.label}`} onclick={() => vm.askRevoke(key)}>Revoke</button></td>
				</tr>
			{/each}
		</tbody>
	</table>
	</div>
{/if}

{#if vm.dialogOpen}
	<CreateAccessKeyDialog {vm} />
{/if}

<style>
	.intro {
		color: var(--color-text-muted);
	}
</style>
