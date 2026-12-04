<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { services } from '$lib/di';
	import { DriveTrashVM } from '$lib/viewmodels/drive/DriveTrashVM.svelte';
	import DriveTrashView from '$lib/views/drive/DriveTrashView.svelte';

	const app = services();
	const vm = new DriveTrashVM(app.drives);

	$effect(() => {
		const driveId = page.params.driveId ?? '';
		untrack(() => void vm.open(driveId));
	});
	$effect(() => untrack(() => vm.follow(app.changes)));
</script>

<DriveTrashView {vm} />
