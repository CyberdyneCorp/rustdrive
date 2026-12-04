<script lang="ts">
	import { untrack, type Snippet } from 'svelte';
	import { page } from '$app/state';
	import { loadServices } from '$lib/di';
	import { ShellVM } from '$lib/viewmodels/ShellVM.svelte';
	import AppShell from '$lib/views/AppShell.svelte';
	import '../app.css';

	let { children }: { children: Snippet } = $props();

	const shell = new ShellVM(async () => (await loadServices()).auth);

	// Guard every navigation.
	$effect(() => {
		const url = page.url;
		untrack(() => void shell.open(url));
	});
</script>

<AppShell {shell}>{@render children()}</AppShell>
