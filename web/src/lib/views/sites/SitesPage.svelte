<script lang="ts">
	import { services } from '$lib/di';
	import { SitesListVM } from '$lib/viewmodels/sites/SitesListVM.svelte';
	import SitesListView from './SitesListView.svelte';

	/** Wires route `/sites`; the API filters the list (the caller's sites, every site for a tenant admin). */
	const app = services();
	const vm = new SitesListVM({
		api: app.sites,
		permissions: async () => (await app.accessKeys.caller()).permissions
	});
	void vm.open();
</script>

<SitesListView {vm} />
