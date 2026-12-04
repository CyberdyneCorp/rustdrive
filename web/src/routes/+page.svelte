<script lang="ts">
	import { services } from '$lib/di';
	import { DriveListVM } from '$lib/viewmodels/drive/DriveListVM.svelte';
	import DriveListView from '$lib/views/drive/DriveListView.svelte';

	const vm = new DriveListVM(services().drives);
	void vm.open();
</script>

<DriveListView {vm} />
