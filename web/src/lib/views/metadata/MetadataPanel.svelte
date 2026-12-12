<script lang="ts">
	import type { MetadataPanelVM } from '$lib/viewmodels/metadata/MetadataPanelVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import JsonEditor from './JsonEditor.svelte';
	import SchemaField from './SchemaField.svelte';

	/**
	 * A file's metadata: its namespaces, and the selected one in a schema form or the JSON editor.
	 * Read-only callers see the same editors disabled and no save, delete or add controls.
	 */
	let { vm }: { vm: MetadataPanelVM } = $props();

	let newNamespace = $state('');
	const namespaceErrorId = $props.id();

	function add(event: SubmitEvent) {
		event.preventDefault();
		if (vm.addNamespace(newNamespace)) newNamespace = '';
	}
</script>

<section class="metadata" aria-label="Metadata">
	<h2>Metadata</h2>
	<ErrorPanel presenter={vm.errors} />
	{#if vm.notFound}
		<p>This file does not exist, or you do not have access to it.</p>
	{:else}
		{#if vm.namespaces.length === 0}
			<p class="empty">No metadata.</p>
		{:else}
			<ul class="namespaces">
				{#each vm.namespaces as namespace (namespace)}
					<li>
						<button type="button" aria-pressed={vm.selected === namespace} onclick={() => void vm.select(namespace)}
								>{namespace}{vm.hasDraft(namespace) ? ' (unsaved)' : ''}</button
							>
					</li>
				{/each}
			</ul>
		{/if}
		{#if vm.canWrite}
			<form class="add" onsubmit={add}>
				<input
					bind:value={newNamespace}
					aria-label="New namespace"
					placeholder="legal.contract"
					aria-invalid={vm.namespaceError ? 'true' : undefined}
					aria-describedby={vm.namespaceError ? namespaceErrorId : undefined}
				/>
				<button type="submit">Add</button>
				{#if vm.namespaceError}<p class="field-error" id={namespaceErrorId}>{vm.namespaceError}</p>{/if}
			</form>
		{/if}
		{#if vm.selected && vm.editor}
			<div class="editor">
				<h3>{vm.selected}</h3>
				{#if !vm.editable}
					<p class="read-only">You can view this metadata but not change it.</p>
				{/if}
				{#if vm.schemaUpdate}
					<p class="hint">
						Checked against schema version {vm.schemaUpdate.stored}; saving checks it against version {vm.schemaUpdate.latest}.
					</p>
				{/if}
				{#if vm.conflict}
					<div class="conflict" role="alert">
						<p>
						Someone changed this document since you opened it. Your edits are kept below but cannot be saved over theirs; reload to
						see the latest version.
					</p>
						<button type="button" onclick={() => void vm.reload()}>Reload latest</button>
					</div>
				{/if}
				{#if vm.editor.kind === 'form'}
					{#each vm.editor.fields as field (field.pointer)}
						<SchemaField form={vm.editor} {field} disabled={!vm.editable} />
					{/each}
					{#each vm.editor.otherErrors as message, index (index)}
						<p class="field-error">{message}</p>
					{/each}
				{:else}
					<JsonEditor editor={vm.editor} disabled={!vm.editable} />
				{/if}
				{#if vm.editable}
					<div class="actions">
						<button type="button" disabled={!vm.canSave} onclick={() => void vm.save()}>Save</button>
						{#if vm.canDelete}
							<button type="button" onclick={() => void vm.remove()}>Delete</button>
						{/if}
					</div>
				{/if}
			</div>
		{/if}
	{/if}
</section>

<style>
	.metadata {
		max-width: 40rem;
	}
	h2 {
		font-size: 1rem;
		margin: 0 0 0.5rem;
	}
	.namespaces {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		list-style: none;
		padding: 0;
	}
	.namespaces button[aria-pressed='true'] {
		font-weight: 600;
	}
	.add {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		margin-bottom: 1rem;
	}
	.conflict {
		border: 1px solid var(--color-warning);
		background: var(--color-warning-soft);
		border-radius: var(--radius-md);
		padding: 0.5rem 0.75rem;
		margin: 0.75rem 0;
	}
	.conflict p {
		margin: 0 0 0.5rem;
	}
	.read-only,
	.hint,
	.empty {
		color: var(--color-text-muted);
		font-size: 0.875rem;
	}
	.field-error {
		color: var(--color-danger);
		font-size: 0.85rem;
		margin: 0;
		flex-basis: 100%;
	}
	.actions {
		display: flex;
		gap: 0.5rem;
		margin-top: 0.75rem;
	}
</style>
