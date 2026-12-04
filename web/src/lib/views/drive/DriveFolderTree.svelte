<script lang="ts">
	import { resolve } from '$app/paths';
	import type { Drive } from '$lib/models/drive/types';
	import type { DriveFolderTreeVM, FolderNode } from '$lib/viewmodels/drive/DriveFolderTreeVM.svelte';
	import DriveFolderTree from './DriveFolderTree.svelte';

	interface Props {
		tree: DriveFolderTreeVM;
		node: FolderNode;
		drive: Drive;
		/** `links` navigates (side panel); `picker` selects a folder (move/copy dialog). */
		mode: 'links' | 'picker';
		/** The root shows the drive's name. */
		isRoot?: boolean;
	}

	let { tree, node, drive, mode, isRoot = false }: Props = $props();

	const label = $derived(isRoot ? drive.name : node.folder.name);
	const selected = $derived(tree.selectedId === node.folder.id);
</script>

<li>
	<button
		type="button"
		class="toggle"
		aria-label={node.expanded ? `Collapse ${label}` : `Expand ${label}`}
		aria-expanded={node.expanded}
		onclick={() => void tree.toggle(node)}>{node.expanded ? '▾' : '▸'}</button
	>
	{#if mode === 'links'}
		<a href={resolve('/drives/[driveId]/folders/[folderId]', { driveId: drive.id, folderId: node.folder.id })} aria-current={selected ? 'page' : undefined}>{label}</a>
	{:else}
		<button type="button" class="pick" class:selected aria-pressed={selected} onclick={() => tree.select(node)}
			>{label}</button
		>
	{/if}
	{#if node.expanded && node.children && node.children.length > 0}
		<ul>
			{#each node.children as child (child.folder.id)}
				<DriveFolderTree {tree} node={child} {drive} {mode} />
			{/each}
		</ul>
	{/if}
</li>

<style>
	li {
		list-style: none;
	}
	ul {
		padding-left: 1rem;
		margin: 0;
	}
	.toggle {
		border: none;
		background: none;
		cursor: pointer;
		width: 1.5rem;
	}
	.pick {
		border: none;
		background: none;
		cursor: pointer;
	}
	.selected,
	a[aria-current] {
		font-weight: 700;
	}
</style>
