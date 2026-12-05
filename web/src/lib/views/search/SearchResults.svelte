<script lang="ts">
	import type { Layout } from '$lib/viewmodels/drive/DriveBrowserVM.svelte';
	import type { SearchVM } from '$lib/viewmodels/search/SearchVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import DriveItems, { type ItemActions } from '../drive/DriveItems.svelte';

	interface Props {
		vm: SearchVM;
		/** The drive browser's list or grid. */
		layout: Layout;
		actions: ItemActions;
	}

	let { vm, layout, actions }: Props = $props();
</script>

<section class="results" aria-label="Search results">
	<ErrorPanel presenter={vm.errors} />
	<p class="summary">Results for <code>{vm.shown}</code></p>
	<!-- No total: the API returns pages without counts, and a short page can still have a next one. -->
	<DriveItems
		items={vm.items}
		{layout}
		sort={vm.sort}
		selection={vm.selection}
		onSort={(orderBy) => void vm.sortBy(orderBy)}
		{actions}
		emptyText={vm.nextPageToken ? 'No matches on this page yet.' : 'No files match.'}
	/>
	{#if vm.nextPageToken}
		<button type="button" disabled={vm.loading} onclick={() => void vm.loadMore()}>Load more</button>
	{/if}
</section>

<style>
	.summary {
		color: #666;
		margin: 0 0 0.5rem;
	}
</style>
