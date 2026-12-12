<script lang="ts">
	import type { HooksAdminVM } from '$lib/viewmodels/hooks/HooksAdminVM.svelte';

	/** Uploads the next version of a component name. */
	let { vm }: { vm: HooksAdminVM } = $props();
	let fileInput: HTMLInputElement | undefined = $state();

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		if ((await vm.upload()) && fileInput) fileInput.value = '';
	}
</script>

<form onsubmit={submit} aria-label="Upload a component">
	<label>
		Name
		<input type="text" autocomplete="off" spellcheck="false" placeholder="reject_executables" bind:value={vm.uploadName} />
	</label>
	<label>
		Component (.wasm)
		<input bind:this={fileInput} type="file" accept=".wasm,application/wasm" onchange={(event) => (vm.uploadFile = event.currentTarget.files?.[0] ?? null)} />
	</label>
	<button type="submit" disabled={vm.errors.busy}>Upload</button>
	{#if vm.uploadError}
		<p class="form-error" role="alert">{vm.uploadError}</p>
	{/if}
</form>

<style>
	form {
		display: flex;
		gap: 0.75rem;
		align-items: flex-end;
		flex-wrap: wrap;
		margin: 0.5rem 0 1rem;
	}
	label {
		display: flex;
		flex-direction: column;
	}
	.form-error {
		color: var(--color-danger);
		margin: 0;
		flex-basis: 100%;
	}
</style>
