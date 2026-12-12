<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { PublicScope } from '$lib/api/public';
	import { loadPublicServices } from '$lib/di';
	import { ErrorPresenterVM } from '$lib/viewmodels/ErrorPresenterVM.svelte';
	import PublicStatus from './PublicStatus.svelte';
	import Icon from '../ui/Icon.svelte';

	/**
	 * The frame of the share-link and file-request pages: no session bar and no sign-in. It loads
	 * the public services (runtime config and the token-only API client) before the page renders.
	 */
	let { scope, children }: { scope: PublicScope; children: Snippet } = $props();

	const loader = new ErrorPresenterVM();
	let ready = $state(false);

	void loader.run(async () => {
		await loadPublicServices();
		ready = true;
	});
</script>

<header class="public-header">
	<span class="brand"><span class="logo" aria-hidden="true"><Icon name="drive" size={18} /></span>Rustdrive</span>
</header>

<main>
	<PublicStatus {scope} presenter={loader} {ready}>{@render children()}</PublicStatus>
</main>

<style>
	.public-header {
		display: flex;
		align-items: center;
		padding: var(--space-3) var(--space-6);
		background: var(--color-surface);
		border-bottom: 1px solid var(--color-border);
	}
	.brand {
		display: inline-flex;
		align-items: center;
		gap: var(--space-2);
		font-size: var(--text-lg);
		font-weight: 700;
		letter-spacing: -0.02em;
	}
	.logo {
		display: grid;
		place-items: center;
		width: 2rem;
		height: 2rem;
		border-radius: var(--radius-md);
		color: var(--color-accent-contrast);
		background: var(--color-accent);
	}
	main {
		width: min(52rem, 100%);
		margin: 0 auto;
		padding: var(--space-7) var(--space-4);
	}
</style>
