<script lang="ts">
	import type { CreatedCredential } from '$lib/viewmodels/accessKeys/AccessKeysVM.svelte';

	/** A just-created credential: its secret shown this once, with a copy action and how to connect. */
	interface Props {
		created: CreatedCredential;
		copied: boolean;
		onCopy: () => void;
		onDone: () => void;
	}

	let { created, copied, onCopy, onDone }: Props = $props();

	const s3 = $derived(created.key.kind === 's3');
	let secretField: HTMLInputElement | undefined = $state();

	// The form this replaces had the focus: move it to the secret, so Escape and Tab stay in the dialog.
	$effect(() => secretField?.focus());
</script>

<div class="created">
	<p class="warning" role="status">
		{copied ? 'Copied.' : 'This secret is shown only now and never again. Copy it before you close this.'}
	</p>
	<dl>
		<dt>{s3 ? 'Access key ID' : 'Username'}</dt>
		<dd><code data-testid="created-key-id">{created.key.id}</code></dd>
		<dt>{s3 ? 'Secret access key' : 'App password'}</dt>
		<dd>
			<input bind:this={secretField} readonly aria-label={s3 ? 'Secret access key' : 'App password'} value={created.secret} autocomplete="off" spellcheck="false" onfocus={(event) => event.currentTarget.select()} />
			<button type="button" onclick={onCopy}>Copy secret</button>
		</dd>
		<dt>{s3 ? 'Endpoint URL' : 'Mount URL'}</dt>
		<dd>
			{#if created.connectionUrl}
				<code data-testid="connection-url">{created.connectionUrl}</code>
			{:else}
				<span class="hint">Ask your administrator for the {s3 ? 'S3 endpoint' : 'WebDAV address'}.</span>
			{/if}
		</dd>
	</dl>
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
	dl {
		display: grid;
		grid-template-columns: max-content 1fr;
		gap: 0.25rem 0.75rem;
		margin: 0 0 0.75rem;
	}
	dd {
		margin: 0;
		display: flex;
		gap: 0.5rem;
		overflow-wrap: anywhere;
	}
	input {
		flex: 1;
		min-width: 14rem;
		font-family: monospace;
	}
	.hint {
		color: var(--color-text-muted);
	}
</style>
