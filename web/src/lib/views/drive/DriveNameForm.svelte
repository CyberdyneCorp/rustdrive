<script lang="ts">
	interface Props {
		label: string;
		submitLabel: string;
		initial?: string;
		/** Resolves to true when the name was accepted; the form then closes. */
		onSubmit: (name: string) => Promise<boolean>;
		onCancel: () => void;
	}

	let { label, submitLabel, initial = '', onSubmit, onCancel }: Props = $props();
	// Seeded once from the prop; the user edits it from there.
	// svelte-ignore state_referenced_locally
	let name = $state(initial);
	let busy = $state(false);

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		busy = true;
		try {
			if (await onSubmit(name)) onCancel();
		} finally {
			busy = false;
		}
	}
</script>

<form class="name-form" onsubmit={submit}>
	<label>
		{label}
		<!-- svelte-ignore a11y_autofocus -->
		<input bind:value={name} required autofocus />
	</label>
	<button type="submit" disabled={busy}>{submitLabel}</button>
	<button type="button" onclick={onCancel}>Cancel</button>
</form>

<style>
	.name-form {
		display: flex;
		gap: 0.5rem;
		align-items: center;
		margin: 0.5rem 0;
	}
</style>
