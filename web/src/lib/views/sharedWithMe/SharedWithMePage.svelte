<script lang="ts">
	import { untrack } from 'svelte';
	import { services } from '$lib/di';
	import { SharedWithMeVM } from '$lib/viewmodels/sharedWithMe/SharedWithMeVM.svelte';
	import SharedWithMeView from './SharedWithMeView.svelte';

	/** Wires the shared-with-me screen and keeps it live on the change feed. */
	const app = services();
	const vm = new SharedWithMeVM({ sharing: app.sharing, downloader: app.downloads });
	void vm.open();

	$effect(() => untrack(() => vm.follow(app.changes)));
</script>

<SharedWithMeView {vm} />
