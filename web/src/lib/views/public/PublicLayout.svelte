<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { PublicScope } from '$lib/api/public';
	import { loadPublicServices } from '$lib/di';
	import { ErrorPresenterVM } from '$lib/viewmodels/ErrorPresenterVM.svelte';
	import PublicStatus from './PublicStatus.svelte';

	/**
	 * The frame of the share-link and file-request pages: no session bar and no sign-in. It loads
	 * the public services (runtime config and the token-only API client) before the page renders.
	 */
	let { scope, children }: { scope: PublicScope; children: Snippet } = $props();

	const services = new ErrorPresenterVM();
	let ready = $state(false);

	void services.run(async () => {
		await loadPublicServices();
		ready = true;
	});
</script>

<header class="public-header">
	<span class="brand">Rustdrive</span>
</header>

<main>
	<PublicStatus {scope} presenter={services} {ready}>{@render children()}</PublicStatus>
</main>

<style>
	.public-header {
		padding: 0.75rem 1rem;
		border-bottom: 1px solid #ddd;
	}
	.brand {
		font-weight: 700;
	}
	main {
		padding: 1rem;
	}
</style>
