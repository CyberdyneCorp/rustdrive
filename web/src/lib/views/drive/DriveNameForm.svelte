<script lang="ts">
	interface Props {
		label: string;
		submitLabel: string;
		initial?: string;
		/** Starts in the field with this many characters of `initial` selected, so that typing replaces them. */
		preselect?: number;
		/** Resolves to true when the name was accepted; the form then closes. */
		onSubmit: (name: string) => Promise<boolean>;
		onCancel: () => void;
	}

	let { label, submitLabel, initial = '', preselect, onSubmit, onCancel }: Props = $props();
	// Seeded once from the prop; the user edits it from there.
	// svelte-ignore state_referenced_locally
	let name = $state(initial);
	let busy = $state(false);

	/** Autofocus alone does nothing while something else has the focus. */
	function startSelected(input: HTMLInputElement) {
		if (preselect === undefined) return;
		input.focus();
		input.setSelectionRange(0, preselect);
	}

	function onkeydown(event: KeyboardEvent) {
		if (event.key !== 'Escape' || event.isComposing) return;
		event.preventDefault();
		event.stopPropagation();
		onCancel();
	}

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

<!-- Escape is a shortcut for the Cancel button. -->
<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<form class="name-form" onsubmit={submit} {onkeydown}>
	<label>
		<span class="label-text">{label}</span>
		<!-- svelte-ignore a11y_autofocus -->
		<input bind:value={name} required autofocus use:startSelected />
	</label>
	<button type="submit" disabled={busy}>{submitLabel}</button>
	<button type="button" onclick={onCancel}>Cancel</button>
</form>

<style>
	.name-form {
		display: flex;
		flex-wrap: wrap;
		gap: var(--space-2);
		align-items: flex-end;
	}
	label {
		display: flex;
		flex-direction: column;
		gap: var(--space-1);
		flex: 1 1 12rem;
		min-width: 0;
	}
	.label-text {
		font-size: var(--text-sm);
		font-weight: 550;
		color: var(--color-text-muted);
	}
	input {
		width: 100%;
	}
</style>
