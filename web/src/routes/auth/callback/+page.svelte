<script lang="ts">
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { services } from '$lib/di';
	import { AuthCallbackVM } from '$lib/viewmodels/AuthCallbackVM.svelte';
	import CallbackView from '$lib/views/CallbackView.svelte';

	// replaceState drops the one-time code from the history. The path is the route the user asked
	// for, already limited to this origin by safeReturnTo, so there is no route id to resolve().
	const vm = new AuthCallbackVM(services().auth, (path) =>
		// eslint-disable-next-line svelte/no-navigation-without-resolve
		goto(path, { replaceState: true })
	);

	onMount(() => void vm.complete(page.url));
</script>

<CallbackView {vm} />
