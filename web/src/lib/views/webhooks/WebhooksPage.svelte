<script lang="ts">
	import { services } from '$lib/di';
	import { WebhooksVM } from '$lib/viewmodels/webhooks/WebhooksVM.svelte';
	import { browserClipboard } from '../share/browserClipboard';
	import WebhooksView from './WebhooksView.svelte';

	/** Wires Settings → Webhooks. */
	const app = services();
	const vm = new WebhooksVM({
		api: app.webhooks,
		permissions: async () => (await app.accessKeys.caller()).permissions,
		files: app.drives,
		clipboard: browserClipboard()
	});
	void vm.open();
</script>

<WebhooksView {vm} />
