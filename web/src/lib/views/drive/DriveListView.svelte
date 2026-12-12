<script lang="ts">
	import type { DriveListVM } from '$lib/viewmodels/drive/DriveListVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { resolve } from '$app/paths';
	import Badge from '../ui/Badge.svelte';
	import EmptyState from '../ui/EmptyState.svelte';
	import Icon from '../ui/Icon.svelte';
	import Spinner from '../ui/Spinner.svelte';

	interface Props {
		vm: DriveListVM;
	}

	let { vm }: Props = $props();
</script>

<header class="page-header">
	<div>
		<h1>Your drives</h1>
		<p>Your personal drive and the shared drives you belong to.</p>
	</div>
</header>
<ErrorPanel presenter={vm.errors} />
{#if vm.loaded && vm.drives.length === 0}
	<div class="table-card"><EmptyState icon="drive" title="You have no drives yet." /></div>
{:else if !vm.loaded && vm.errors.busy}
	<Spinner label="Loading drives" showLabel />
{:else}
	<ul class="drives">
		{#each vm.drives as drive (drive.id)}
			<li>
				<span class="art" class:shared={drive.kind !== 'personal'}><Icon name={drive.kind === 'personal' ? 'drive' : 'users'} size={22} /></span>
				<a class="name" href={resolve('/drives/[driveId]', { driveId: drive.id })}>{drive.name}</a>
				<span class="kind"><Badge tone={drive.kind === 'personal' ? 'accent' : 'success'}>{drive.kind === 'personal' ? 'Personal' : 'Shared'}</Badge></span>
			</li>
		{/each}
	</ul>
	{#if vm.nextPageToken}
		<div class="more"><button type="button" onclick={() => void vm.loadMore()}>Load more</button></div>
	{/if}
{/if}

<style>
	.drives {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(16rem, 1fr));
		gap: var(--space-4);
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.drives li {
		position: relative;
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: var(--space-3);
		padding: var(--space-5);
		background: var(--color-surface);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
		box-shadow: var(--shadow-sm);
		transition:
			border-color var(--duration) ease,
			box-shadow var(--duration) ease;
	}
	.drives li:hover {
		border-color: var(--color-accent);
		box-shadow: var(--shadow-md);
	}
	.art {
		display: grid;
		place-items: center;
		width: 2.75rem;
		height: 2.75rem;
		border-radius: var(--radius-md);
		color: var(--color-accent);
		background: var(--color-accent-soft);
	}
	.art.shared {
		color: var(--color-success);
		background: var(--color-success-soft);
	}
	.name {
		font-size: var(--text-lg);
		font-weight: 600;
		color: var(--color-text);
		overflow-wrap: anywhere;
	}
	/* The whole card is the link's target. */
	.name::after {
		content: '';
		position: absolute;
		inset: 0;
		border-radius: inherit;
	}
	.name:hover {
		text-decoration: none;
	}
	.more {
		display: flex;
		justify-content: center;
		margin-top: var(--space-4);
	}
</style>
