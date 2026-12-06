<script lang="ts">
	import type { AccessKeysVM } from '$lib/viewmodels/accessKeys/AccessKeysVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate } from '../drive/driveFormat';
	import { expiryText, KIND_LABELS, lastUsedText, scopeText } from './accessKeysText';
	import CreateAccessKeyDialog from './CreateAccessKeyDialog.svelte';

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

<h1>Access keys</h1>
<p class="intro">S3 access keys and WebDAV app passwords let other apps reach your files as you. Revoke any you no longer use.</p>
{#if !vm.dialogOpen}
	<ErrorPanel presenter={vm.errors} />
{/if}

{#if vm.canCreate}
	<button type="button" onclick={() => vm.openCreate()}>New credential</button>
{/if}

{#if vm.confirming}
	<div class="confirm" role="alertdialog" aria-label="Revoke credential" tabindex="-1" onkeydown={onConfirmKeydown}>
		<p>Revoke “{vm.confirming.label}”? Apps using it stop working at once.</p>
		<button type="button" disabled={vm.errors.busy} onclick={() => void vm.confirmRevoke()}>Revoke</button>
		<button type="button" bind:this={cancelButton} onclick={() => vm.cancelRevoke()}>Cancel</button>
	</div>
{/if}

{#if vm.loaded && vm.keys.length === 0}
	<p class="empty">You have no access keys or app passwords.</p>
{:else if vm.keys.length > 0}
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
					<td><button type="button" aria-label={`Revoke ${key.label}`} onclick={() => vm.askRevoke(key)}>Revoke</button></td>
				</tr>
			{/each}
		</tbody>
	</table>
{/if}

{#if vm.dialogOpen}
	<CreateAccessKeyDialog {vm} />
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
	.keys {
		width: 100%;
		border-collapse: collapse;
		margin-top: 0.75rem;
	}
	.keys th,
	.keys td {
		text-align: left;
		padding: 0.25rem 0.5rem;
		border-bottom: 1px solid #eee;
		overflow-wrap: anywhere;
	}
	.visually-hidden {
		position: absolute;
		width: 1px;
		height: 1px;
		overflow: hidden;
		clip-path: inset(50%);
	}
</style>
