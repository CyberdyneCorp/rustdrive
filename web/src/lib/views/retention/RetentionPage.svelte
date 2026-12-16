<script lang="ts">
	import { services } from '$lib/di';
	import { RetentionAdminVM } from '$lib/viewmodels/retention/RetentionAdminVM.svelte';
	import RetentionAdminView from './RetentionAdminView.svelte';

	/** Wires Admin → Retention; the view model reads the permissions before any retention or hold call. */
	const app = services();
	const vm = new RetentionAdminVM({
		retention: app.retention,
		legalHolds: app.legalHolds,
		files: app.drives,
		permissions: async () => (await app.accessKeys.caller()).permissions
	});
	void vm.open();
</script>

<RetentionAdminView {vm} />
