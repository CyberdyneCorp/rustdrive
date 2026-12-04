<script lang="ts">
	import type { AuthCallbackVM } from '$lib/viewmodels/AuthCallbackVM.svelte';

	let { vm }: { vm: AuthCallbackVM } = $props();
</script>

{#if vm.failure}
	<div role="alert">
		<p>{vm.failure}</p>
		<button type="button" onclick={() => void vm.signInAgain()}>Sign in again</button>
	</div>
{:else}
	<p>Signing you in…</p>
{/if}
