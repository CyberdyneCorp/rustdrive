<script lang="ts">
	import { untrack } from 'svelte';
	import { publicServices } from '$lib/di';
	import { browserSaveFile } from '$lib/models/drive/download';
	import { PublicLinkVM } from '$lib/viewmodels/public/PublicLinkVM.svelte';
	import PublicLinkView from './PublicLinkView.svelte';
	import PublicStatus from './PublicStatus.svelte';

	/** Wires the `/s/{token}` page. Routes key it by token, so another token gets a fresh one. */
	let { token }: { token: string } = $props();

	const vm = new PublicLinkVM({ api: publicServices().publicApi, save: browserSaveFile(document) });

	$effect(() => {
		const current = token;
		untrack(() => void vm.open(current));
	});
	$effect(() => () => vm.close());
</script>

<PublicStatus scope="s" presenter={vm.errors} ready={vm.ready}>
	<PublicLinkView {vm} />
</PublicStatus>
