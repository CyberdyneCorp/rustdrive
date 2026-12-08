<script lang="ts">
	import { untrack } from 'svelte';
	import { services } from '$lib/di';
	import { StorageStatusVM } from '$lib/viewmodels/storage/StorageStatusVM.svelte';
	import { browserClipboard } from '../share/browserClipboard';
	import StorageStatus from './StorageStatus.svelte';

	/**
	 * Wires the storage panel of one file (phase 6, decision C23), mounted next to the file's
	 * metadata on the preview page and in the drive browser's side area. It follows the change
	 * feed, so pins and archives that complete show without a reload.
	 */
	let { fileId, onClose }: { fileId: string; onClose?: () => void } = $props();

	const app = services();
	const vm = new StorageStatusVM({
		storage: app.storage,
		permissions: async () => (await app.accessKeys.caller()).permissions,
		clipboard: browserClipboard()
	});

	$effect(() => {
		const file = fileId;
		untrack(() => void vm.open(file));
	});
	$effect(() => untrack(() => vm.follow(app.changes)));
</script>

<StorageStatus {vm} {onClose} />
