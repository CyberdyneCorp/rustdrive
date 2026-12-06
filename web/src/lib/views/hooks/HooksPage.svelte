<script lang="ts">
	import { services } from '$lib/di';
	import { HooksAdminVM } from '$lib/viewmodels/hooks/HooksAdminVM.svelte';
	import HooksAdminView from './HooksAdminView.svelte';

	/** Wires Admin → Upload hooks; the view model checks `drive.admin.hooks` before any hook call. */
	const app = services();
	const vm = new HooksAdminVM({
		api: app.hooks,
		permissions: async () => (await app.accessKeys.caller()).permissions,
		files: app.drives
	});
	void vm.open();
</script>

<HooksAdminView {vm} />
