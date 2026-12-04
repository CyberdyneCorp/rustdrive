<script lang="ts">
	import type { Drive, DriveFile } from '$lib/models/drive/types';
	import { resolve } from '$app/paths';

	interface Props {
		drive: Drive;
		/** From the drive root down to the open folder. */
		path: DriveFile[];
	}

	let { drive, path }: Props = $props();
</script>

<nav aria-label="Breadcrumbs">
	<ol class="breadcrumbs">
		{#each path as folder, index (folder.id)}
			<li>
				{#if index === path.length - 1}
					<span aria-current="page">{index === 0 ? drive.name : folder.name}</span>
				{:else}
					<a href={resolve('/drives/[driveId]/folders/[folderId]', { driveId: drive.id, folderId: folder.id })}>{index === 0 ? drive.name : folder.name}</a>
				{/if}
			</li>
		{/each}
	</ol>
</nav>

<style>
	.breadcrumbs {
		display: flex;
		flex-wrap: wrap;
		list-style: none;
		padding: 0;
		margin: 0 0 0.75rem;
	}
	.breadcrumbs li + li::before {
		content: '/';
		padding: 0 0.5rem;
		color: #888;
	}
</style>
