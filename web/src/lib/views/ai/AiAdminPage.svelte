<script lang="ts">
	import { services } from '$lib/di';
	import { AiAdminVM } from '$lib/viewmodels/ai/AiAdminVM.svelte';
	import AiAdminView from './AiAdminView.svelte';

	/** Wires Admin → AI; the view model checks `drive.admin.ai` before any other call. */
	const app = services();
	const vm = new AiAdminVM({
		api: app.aiAdmin,
		permissions: async () => (await app.accessKeys.caller()).permissions
	});
	void vm.open();
</script>

<AiAdminView {vm} />
