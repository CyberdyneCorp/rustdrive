<script lang="ts">
	import type { Drive, FolderTarget } from '$lib/models/drive/types';
	import type { DriveFolderTreeVM } from '$lib/viewmodels/drive/DriveFolderTreeVM.svelte';
	import Button from '../ui/Button.svelte';
	import Dialog from '../ui/Dialog.svelte';
	import DriveFolderTree from './DriveFolderTree.svelte';

	interface Props {
		/** A tree of its own, so picking does not change the side panel. */
		tree: DriveFolderTreeVM;
		drive: Drive;
		title: string;
		confirmLabel: string;
		onConfirm: (folder: FolderTarget) => void;
		onCancel: () => void;
	}

	let { tree, drive, title, confirmLabel, onConfirm, onCancel }: Props = $props();

	function confirm() {
		const node = tree.selected;
		if (node) onConfirm({ id: node.folder.id, name: node === tree.root ? drive.name : node.folder.name });
	}
</script>

<Dialog {title} description="Choose the destination folder." onClose={onCancel}>
	{#if tree.root}
		<ul class="tree">
			<DriveFolderTree {tree} node={tree.root} {drive} mode="picker" isRoot />
		</ul>
	{/if}
	<div class="buttons">
		<Button onclick={onCancel}>Cancel</Button>
		<Button variant="primary" disabled={!tree.selectedId} onclick={confirm}>{confirmLabel}</Button>
	</div>
</Dialog>

<style>
	.tree {
		max-height: 50vh;
		overflow-y: auto;
		padding: var(--space-2);
		margin: 0 0 var(--space-4);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
		background: var(--color-bg);
	}
	.buttons {
		display: flex;
		justify-content: flex-end;
		gap: var(--space-2);
	}
</style>
