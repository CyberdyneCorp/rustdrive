<script lang="ts">
	import type { Layout } from '$lib/viewmodels/drive/DriveBrowserVM.svelte';
	import type { SearchVM } from '$lib/viewmodels/search/SearchVM.svelte';
	import DriveItems, { type KeyScope } from '../drive/DriveItems.svelte';
	import type { ItemActions } from '../drive/itemMenus';

	interface Props {
		vm: SearchVM;
		/** The drive browser's list or grid. */
		layout: Layout;
		actions: ItemActions;
		keys: KeyScope;
	}

	let { vm, layout, actions, keys }: Props = $props();
</script>

<section class="results" aria-label="Search results">
	<p class="summary">Results for <code>{vm.shown}</code></p>
	<!-- No total: the API returns pages without counts, and a short page can still have a next one. -->
	<DriveItems
		items={vm.items}
		{layout}
		sort={vm.sort}
		selection={vm.selection}
		onSort={(orderBy) => void vm.sortBy(orderBy)}
		{actions}
		{keys}
		emptyText={vm.nextPageToken ? 'No matches on this page yet.' : 'No files match.'}
		emptyHint={vm.nextPageToken ? 'Load more to look further.' : 'Try other words, or a label: or name ~ query.'}
		emptyIcon="search"
	/>
	{#if vm.nextPageToken}
		<div class="more"><button type="button" disabled={vm.loading} onclick={() => void vm.loadMore()}>Load more</button></div>
	{/if}
</section>

<style>
	.summary {
		color: var(--color-text-muted);
		margin: 0 0 var(--space-3);
	}
	.more {
		display: flex;
		justify-content: center;
		margin-top: var(--space-4);
	}
</style>
