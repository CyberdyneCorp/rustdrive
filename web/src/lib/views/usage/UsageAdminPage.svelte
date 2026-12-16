<script lang="ts">
	import { services } from '$lib/di';
	import { UsageAdminVM } from '$lib/viewmodels/usage/UsageAdminVM.svelte';
	import UsageAdminView from './UsageAdminView.svelte';

	/** Wires Admin → Usage; the view model checks `drive.admin.quotas` before any admin usage call. */
	const app = services();
	const vm = new UsageAdminVM({
		api: app.usage,
		permissions: async () => (await app.accessKeys.caller()).permissions
	});
	void vm.open();
</script>

<UsageAdminView {vm} />
