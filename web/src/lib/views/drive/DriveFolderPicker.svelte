<script lang="ts">
	import type { Drive } from '$lib/models/drive/types';
	import type { DriveFolderTreeVM } from '$lib/viewmodels/drive/DriveFolderTreeVM.svelte';
	import DriveFolderTree from './DriveFolderTree.svelte';

	interface Props {
		/** A tree of its own, so picking does not change the side panel. */
		tree: DriveFolderTreeVM;
		drive: Drive;
		title: string;
		confirmLabel: string;
		onConfirm: (folderId: string) => void;
		onCancel: () => void;
	}

	let { tree, drive, title, confirmLabel, onConfirm, onCancel }: Props = $props();
</script>

<div class="picker" role="dialog" aria-label={title}>
	<h2>{title}</h2>
	{#if tree.root}
		<ul class="tree">
			<DriveFolderTree {tree} node={tree.root} {drive} mode="picker" isRoot />
		</ul>
	{/if}
	<div class="buttons">
		<button type="button" disabled={!tree.selectedId} onclick={() => tree.selectedId && onConfirm(tree.selectedId)}
			>{confirmLabel}</button
		>
		<button type="button" onclick={onCancel}>Cancel</button>
	</div>
</div>

<style>
	.picker {
		border: 1px solid #bbb;
		border-radius: 6px;
		padding: 0.75rem 1rem;
		margin: 0.5rem 0;
		background: #fafafa;
	}
	h2 {
		font-size: 1rem;
		margin: 0 0 0.5rem;
	}
	.tree {
		padding: 0;
		margin: 0 0 0.5rem;
	}
	.buttons {
		display: flex;
		gap: 0.5rem;
	}
</style>
