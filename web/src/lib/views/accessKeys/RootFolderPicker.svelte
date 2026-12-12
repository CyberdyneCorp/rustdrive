<script lang="ts">
	import type { RootFolderPickerVM } from '$lib/viewmodels/accessKeys/RootFolderPickerVM.svelte';
	import DriveFolderTree from '../drive/DriveFolderTree.svelte';

	/** Picks a credential's root: a drive the caller can open, then one of its folders. */
	interface Props {
		picker: RootFolderPickerVM;
		onUse: () => void;
		onCancel: () => void;
	}

	let { picker, onUse, onCancel }: Props = $props();
</script>

<div class="picker" role="group" aria-label="Choose a root folder">
	<label>
		Drive
		<select value={picker.drive?.id ?? ''} onchange={(event) => void picker.chooseDrive(event.currentTarget.value)}>
			<option value="" disabled>Choose a drive</option>
			{#each picker.drives as drive (drive.id)}
				<option value={drive.id}>{drive.name}</option>
			{/each}
		</select>
	</label>
	{#if picker.tree.root && picker.drive}
		<ul class="tree">
			<DriveFolderTree tree={picker.tree} node={picker.tree.root} drive={picker.drive} mode="picker" isRoot />
		</ul>
	{/if}
	<div class="buttons">
		<button type="button" disabled={!picker.picked} onclick={onUse}>Use this folder</button>
		<button type="button" onclick={onCancel}>Cancel</button>
	</div>
</div>

<style>
	.picker {
		border: 1px solid var(--color-border-strong);
		border-radius: var(--radius-md);
		padding: 0.5rem 0.75rem;
		margin: 0.5rem 0;
		background: var(--color-surface-muted);
	}
	.tree {
		padding: 0;
		margin: 0.5rem 0;
	}
	.buttons {
		display: flex;
		gap: 0.5rem;
	}
</style>
