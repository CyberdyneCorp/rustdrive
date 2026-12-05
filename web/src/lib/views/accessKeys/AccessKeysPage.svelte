<script lang="ts">
	import { services } from '$lib/di';
	import { AccessKeysVM } from '$lib/viewmodels/accessKeys/AccessKeysVM.svelte';
	import { browserClipboard } from '../share/browserClipboard';
	import AccessKeysView from './AccessKeysView.svelte';

	/** Wires Settings → Access keys. */
	const app = services();
	const vm = new AccessKeysVM({
		service: app.accessKeys,
		files: app.drives,
		clipboard: browserClipboard(),
		endpoints: { s3Url: app.config.s3Url, davUrl: app.config.davUrl }
	});
	void vm.open();
</script>

<AccessKeysView {vm} />
