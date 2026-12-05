<script lang="ts">
	import { untrack } from 'svelte';
	import { services } from '$lib/di';
	import { MetadataPanelVM } from '$lib/viewmodels/metadata/MetadataPanelVM.svelte';
	import MetadataPanel from './MetadataPanel.svelte';

	/** Wires the metadata panel of the file a page shows; the drive tells whether the caller may write. */
	let { fileId, driveId }: { fileId: string; driveId: string } = $props();

	const app = services();
	const vm = new MetadataPanelVM({ metadata: app.metadata, drives: app.drives });

	$effect(() => {
		const [file, drive] = [fileId, driveId];
		untrack(() => void vm.open(file, drive));
	});
	$effect(() => untrack(() => vm.follow(app.changes)));
</script>

<MetadataPanel {vm} />
