<script lang="ts">
	import { untrack, type Snippet } from 'svelte';
	import { page } from '$app/state';
	import { loadServices, services } from '$lib/di';
	import { isPublicLinkPath } from '$lib/models/auth/guard';
	import { ShellVM } from '$lib/viewmodels/ShellVM.svelte';
	import { UsageVM } from '$lib/viewmodels/usage/UsageVM.svelte';
	import AppShell from '$lib/views/AppShell.svelte';
	import '../app.css';

	let { children }: { children: Snippet } = $props();

	const shell = new ShellVM(
		async () => (await loadServices()).auth,
		undefined,
		async () => (await (await loadServices()).accessKeys.caller()).permissions
	);
	// Share-link and file-request pages have their own layout and never touch the session.
	const publicPage = $derived(isPublicLinkPath(page.url.pathname));

	// One usage view model per signed-in user: re-signing in for an admin screen keeps it (and a
	// dismissed banner); signing out stops it.
	const subject = $derived(shell.user?.subject ?? null);
	let usage = $state<UsageVM | null>(null);
	$effect(() => {
		if (subject === null) return;
		const vm = untrack(() => {
			const app = services();
			return new UsageVM({ api: app.usage, changes: app.changes });
		});
		vm.start();
		usage = vm;
		return () => {
			vm.stop();
			usage = null;
		};
	});

	// Guard every navigation.
	$effect(() => {
		const url = page.url;
		if (isPublicLinkPath(url.pathname)) return;
		untrack(() => void shell.open(url));
	});
</script>

{#if publicPage}
	{@render children()}
{:else}
	<AppShell {shell} {usage} path={page.url.pathname} driveId={page.params.driveId}>{@render children()}</AppShell>
{/if}
