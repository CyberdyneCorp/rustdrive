<script lang="ts">
	import { resolve } from '$app/paths';
	import type { Drive } from '$lib/models/drive/types';
	import type { DriveDragVM } from '$lib/viewmodels/drive/DriveDragVM';
	import type { DriveFolderTreeVM, FolderNode } from '$lib/viewmodels/drive/DriveFolderTreeVM.svelte';
	import DriveFolderTree from './DriveFolderTree.svelte';
	import Icon from '../ui/Icon.svelte';
	import { dropTarget } from './dropTarget';

	interface Props {
		tree: DriveFolderTreeVM;
		node: FolderNode;
		drive: Drive;
		/** `links` navigates (side panel); `picker` selects a folder (move/copy dialog). */
		mode: 'links' | 'picker';
		/** The root shows the drive's name. */
		isRoot?: boolean;
		/** With it, the folders take dragged items and files. */
		drag?: DriveDragVM | null;
	}

	let { tree, node, drive, mode, isRoot = false, drag = null }: Props = $props();

	const label = $derived(isRoot ? drive.name : node.folder.name);
	const selected = $derived(tree.selectedId === node.folder.id);
</script>

<li>
	<div class="node" class:selected use:dropTarget={drag && { drag, folder: { id: node.folder.id, name: label }, node }}>
		<button
			type="button"
			class="toggle"
			class:expanded={node.expanded}
			aria-label={node.expanded ? `Collapse ${label}` : `Expand ${label}`}
			title={node.expanded ? `Collapse ${label}` : `Expand ${label}`}
			aria-expanded={node.expanded}
			onclick={() => void tree.toggle(node)}><Icon name="chevron-right" size={14} /></button
		>
		{#if mode === 'links'}
			<a class="target" href={resolve('/drives/[driveId]/folders/[folderId]', { driveId: drive.id, folderId: node.folder.id })} aria-current={selected ? 'page' : undefined}
				><Icon name={isRoot ? 'drive' : 'folder'} size={16} /><span>{label}</span></a
			>
		{:else}
			<button type="button" class="target pick" aria-pressed={selected} onclick={() => tree.select(node)}
				><Icon name={isRoot ? 'drive' : 'folder'} size={16} /><span>{label}</span></button
			>
		{/if}
	</div>
	{#if node.expanded && node.children && node.children.length > 0}
		<ul>
			{#each node.children as child (child.folder.id)}
				<DriveFolderTree {tree} node={child} {drive} {mode} {drag} />
			{/each}
		</ul>
	{/if}
</li>

<style>
	li {
		list-style: none;
	}
	ul {
		padding-left: var(--space-4);
		margin: 0;
	}
	.node {
		display: flex;
		align-items: center;
		gap: 2px;
		border-radius: var(--radius-md);
	}
	.node:hover {
		background: var(--color-hover);
	}
	.node.selected {
		background: var(--color-accent-soft);
	}
	.toggle {
		flex: none;
		width: 1.5rem;
		min-height: 1.75rem;
		padding: 0;
		color: var(--color-text-muted);
		background: none;
		border: none;
		box-shadow: none;
	}
	.toggle:hover:not(:disabled) {
		background: none;
		color: var(--color-text);
	}
	.toggle :global(.icon) {
		transition: transform var(--duration) ease;
	}
	.toggle.expanded :global(.icon) {
		transform: rotate(90deg);
	}
	.target {
		display: flex;
		flex: 1;
		align-items: center;
		gap: var(--space-2);
		min-width: 0;
		min-height: 1.75rem;
		padding: 0 var(--space-2) 0 0;
		font-weight: 500;
		color: var(--color-text);
	}
	.target span {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.target :global(.icon) {
		color: var(--color-file-folder);
	}
	a.target:hover {
		text-decoration: none;
	}
	.pick {
		justify-content: flex-start;
		background: none;
		border: none;
		box-shadow: none;
	}
	.pick:hover:not(:disabled),
	.pick[aria-pressed='true'] {
		background: none;
		color: var(--color-text);
	}
	.selected .target {
		color: var(--color-accent);
		font-weight: 600;
	}
</style>
