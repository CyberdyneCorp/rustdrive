<script lang="ts">
	/** A just-created subscription's signing secret, shown this once, with a copy action. */
	interface Props {
		secret: string;
		copied: boolean;
		onCopy: () => void;
		onDone: () => void;
	}

	let { secret, copied, onCopy, onDone }: Props = $props();
	let secretField: HTMLInputElement | undefined = $state();

	// The form this replaces had the focus: move it to the secret, so Escape and Tab stay in the dialog.
	$effect(() => secretField?.focus());
</script>

<div class="created">
	<p class="warning" role="status">
		{copied ? 'Copied.' : 'This signing secret is shown only now and never again. Copy it before you close this.'}
	</p>
	<p class="hint">Verify each delivery's <code>webhook-signature</code> header with it (Standard Webhooks).</p>
	<div class="secret">
		<input bind:this={secretField} readonly aria-label="Signing secret" value={secret} autocomplete="off" spellcheck="false" onfocus={(event) => event.currentTarget.select()} />
		<button type="button" onclick={onCopy}>Copy secret</button>
	</div>
	<button type="button" onclick={onDone}>Done</button>
</div>

<style>
	.created {
		border: 1px solid var(--color-accent);
		background: var(--color-accent-soft);
		border-radius: var(--radius-md);
		padding: 0.5rem 0.75rem;
		margin: 0.75rem 0;
	}
	.warning {
		font-weight: 600;
		margin: 0 0 0.5rem;
	}
	.hint {
		margin: 0 0 0.5rem;
	}
	.secret {
		display: flex;
		gap: 0.5rem;
		margin-bottom: 0.75rem;
	}
	input {
		flex: 1;
		min-width: 14rem;
		font-family: monospace;
	}
</style>
