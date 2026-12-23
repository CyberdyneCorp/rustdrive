<script lang="ts">
	import type { Drive, DriveFile } from '$lib/models/drive/types';
	import type { DriveDragVM } from '$lib/viewmodels/drive/DriveDragVM';
	import { resolve } from '$app/paths';
	import Icon from '../ui/Icon.svelte';
	import { dropTarget } from './dropTarget';

	interface Props {
		drive: Drive;
		/** From the drive root down to the open folder. */
		path: DriveFile[];
		/** With it, every folder but the open one takes dragged items and files. */
		drag?: DriveDragVM | null;
	}

	let { drive, path, drag = null }: Props = $props();
</script>

<nav aria-label="Breadcrumbs">
	<ol class="breadcrumbs">
		{#each path as folder, index (folder.id)}
			{@const name = index === 0 ? drive.name : folder.name}
			<li>
				{#if index > 0}<span class="sep"><Icon name="chevron-right" size={16} /></span>{/if}
				{#if index === path.length - 1}
					<span aria-current="page">{name}</span>
				{:else}
					<a
						href={resolve('/drives/[driveId]/folders/[folderId]', { driveId: drive.id, folderId: folder.id })}
						use:dropTarget={drag && { drag, folder: { id: folder.id, name } }}>{name}</a
					>
				{/if}
			</li>
		{/each}
	</ol>
</nav>

<style>
	.breadcrumbs {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		list-style: none;
		padding: 0;
		margin: 0;
		font-size: var(--text-xl);
		font-weight: 650;
		letter-spacing: -0.01em;
	}
	li {
		display: inline-flex;
		align-items: center;
		min-width: 0;
	}
	a {
		color: var(--color-text-muted);
		padding: 0 var(--space-1);
		border-radius: var(--radius-sm);
	}
	a:hover {
		color: var(--color-text);
		background: var(--color-hover);
		text-decoration: none;
	}
	[aria-current='page'] {
		padding: 0 var(--space-1);
		color: var(--color-text);
		overflow-wrap: anywhere;
	}
	.sep {
		display: inline-flex;
		color: var(--color-text-muted);
	}
</style>
