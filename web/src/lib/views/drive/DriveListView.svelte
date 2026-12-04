<script lang="ts">
	import type { DriveListVM } from '$lib/viewmodels/drive/DriveListVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { resolve } from '$app/paths';

	interface Props {
		vm: DriveListVM;
	}

	let { vm }: Props = $props();
</script>

<h1>Your drives</h1>
<ErrorPanel presenter={vm.errors} />
{#if vm.loaded && vm.drives.length === 0}
	<p>You have no drives yet.</p>
{:else}
	<ul class="drives">
		{#each vm.drives as drive (drive.id)}
			<li>
				<a href={resolve('/drives/[driveId]', { driveId: drive.id })}>{drive.name}</a>
				<span class="kind">{drive.kind === 'personal' ? 'Personal' : 'Shared'}</span>
			</li>
		{/each}
	</ul>
	{#if vm.nextPageToken}
		<button type="button" onclick={() => void vm.loadMore()}>Load more</button>
	{/if}
{/if}

<style>
	.drives {
		list-style: none;
		padding: 0;
	}
	.drives li {
		display: flex;
		gap: 1rem;
		padding: 0.5rem 0;
		border-bottom: 1px solid #eee;
	}
	.kind {
		color: #666;
	}
</style>
