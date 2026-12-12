<script lang="ts">
	/** A just-created link, shown this once with a copy action. */
	interface Props {
		label: string;
		url: string;
		copied: boolean;
		onCopy: () => void;
		onDone: () => void;
	}

	let { label, url, copied, onCopy, onDone }: Props = $props();
</script>

<div class="created">
	<label>
		{label}
		<input readonly value={url} onfocus={(event) => event.currentTarget.select()} />
	</label>
	<button type="button" class="button-primary" onclick={onCopy}>Copy link</button>
	<button type="button" onclick={onDone}>Done</button>
	<p class="hint" role="status">
		{copied ? 'Copied.' : 'This link is shown only now. Copy it before you close this.'}
	</p>
</div>

<style>
	.created {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		align-items: flex-end;
		border: 1px solid var(--color-accent);
		background: var(--color-accent-soft);
		border-radius: var(--radius-md);
		padding: var(--space-3) var(--space-4);
		margin: 0.75rem 0;
	}
	label {
		display: flex;
		flex-direction: column;
		flex: 1;
		min-width: 14rem;
		font-size: 0.875rem;
	}
	.hint {
		flex-basis: 100%;
		margin: 0;
		font-size: 0.875rem;
	}
</style>
