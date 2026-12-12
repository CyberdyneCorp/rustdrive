<script lang="ts">
	import { DEFAULT_LABEL_COLOR, type FileLabelsVM } from '$lib/viewmodels/labels/FileLabelsVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import LabelChips from './LabelChips.svelte';

	interface Props {
		vm: FileLabelsVM;
	}

	let { vm }: Props = $props();

	let name = $state('');
	let color = $state(DEFAULT_LABEL_COLOR);
	const listId = $props.id();

	async function add(event: SubmitEvent) {
		event.preventDefault();
		if (await vm.attachByName(name, color)) name = '';
	}
</script>

<div class="file-labels" data-testid="file-labels">
	<ErrorPanel presenter={vm.errors} />
	{#if vm.attached.length === 0}
		<span class="none">No labels</span>
	{:else}
		<LabelChips labels={vm.attached} onRemove={vm.readOnly ? undefined : (label) => void vm.detach(label)} disabled={vm.busy} />
	{/if}
	{#if vm.readOnly}
		<p class="hint">You can see these labels but not change them.</p>
	{:else}
		<form class="add" onsubmit={add}>
			<label>
				Add label
				<input list={listId} bind:value={name} disabled={vm.busy} />
			</label>
			<datalist id={listId}>
				{#each vm.available as label (label.id)}<option value={label.name}></option>{/each}
			</datalist>
			<label>
				Color for a new label
				<input type="color" bind:value={color} disabled={vm.busy} />
			</label>
			<button type="submit" disabled={vm.busy || name.trim() === ''}>Add</button>
		</form>
		{#if vm.inputError}<p class="hint" role="alert">{vm.inputError}</p>{/if}
	{/if}
</div>

<style>
	.file-labels {
		display: flex;
		flex-direction: column;
		gap: var(--space-3);
	}
	.add {
		display: flex;
		flex-wrap: wrap;
		gap: var(--space-2);
		align-items: flex-end;
	}
	.add label {
		display: flex;
		flex-direction: column;
		gap: var(--space-1);
		font-size: var(--text-sm);
		font-weight: 550;
	}
	.add input[type='color'] {
		width: 3rem;
		height: var(--control-height);
		padding: 2px;
		background: var(--color-surface);
		border: 1px solid var(--color-border-strong);
		border-radius: var(--radius-md);
	}
	.none,
	.hint {
		color: var(--color-text-muted);
		margin: 0;
	}
</style>
