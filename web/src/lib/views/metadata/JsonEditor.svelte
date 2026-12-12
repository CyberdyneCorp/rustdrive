<script lang="ts">
	import type { JsonDocumentVM } from '$lib/viewmodels/metadata/JsonDocumentVM.svelte';

	/** The JSON editor of a namespace without a schema form. */
	interface Props {
		editor: JsonDocumentVM;
		disabled: boolean;
	}

	let { editor, disabled }: Props = $props();
</script>

<label for="metadata-json">Document (JSON)</label>
<textarea
	id="metadata-json"
	value={editor.text}
	{disabled}
	oninput={(event) => editor.set(event.currentTarget.value)}
	rows="10"
	spellcheck="false"
	aria-invalid={editor.error ? 'true' : undefined}
></textarea>
{#if editor.error && !disabled}<p class="field-error">{editor.error}</p>{/if}
{#each editor.violations as violation, index (index)}
	<p class="field-error">{violation}</p>
{/each}

<style>
	textarea {
		display: block;
		width: 100%;
		box-sizing: border-box;
		font-family: monospace;
	}
	.field-error {
		color: var(--color-danger);
		font-size: 0.85rem;
		margin: 0.25rem 0 0;
	}
</style>
