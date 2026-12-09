<script lang="ts">
	import { untrack } from 'svelte';
	import { services } from '$lib/di';
	import { PublishDialogVM } from '$lib/viewmodels/sites/PublishDialogVM.svelte';
	import PublishDialogView from './PublishDialogView.svelte';

	/**
	 * Wires the publish dialog of one folder (phase 6, decision C23), opened from the drive
	 * browser's toolbar for holders of `drive.site.publish`.
	 */
	let { folderId, folderName, onClose }: { folderId: string; folderName: string; onClose: () => void } = $props();

	const app = services();
	const vm = $derived(new PublishDialogVM({ api: app.sites, folderId }));

	$effect(() => {
		const current = vm;
		untrack(() => void current.open());
	});
</script>

<PublishDialogView {vm} {folderName} {onClose} />
