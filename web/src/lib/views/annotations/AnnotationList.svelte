<script lang="ts">
	import type { AnnotationTool } from '$lib/viewmodels/annotations/anchors';
	import type { AnnotationItem, AnnotationLayerVM } from '$lib/viewmodels/annotations/AnnotationLayerVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';

	/** The annotations of the previewed file, the note of a new one, and their actions. */
	let { layer, tool }: { layer: AnnotationLayerVM; tool: AnnotationTool | null } = $props();

	const HINTS: Record<AnnotationTool, string> = {
		text: 'Select text in the preview to annotate it.',
		box: 'Drag a box on the preview to annotate it.',
		time: 'Mark a start and an end while it plays to annotate a span.'
	};
</script>

{#snippet actions(item: AnnotationItem)}
	<button type="button" onclick={() => void layer.setResolved(item, !item.resolved)}>
		{item.resolved ? 'Reopen' : 'Resolve'}
	</button>
	{#if item.mine}
		<button type="button" onclick={() => layer.startEdit(item)}>Edit</button>
		<button type="button" onclick={() => void layer.remove(item)}>Delete</button>
	{/if}
{/snippet}

<section class="annotations" aria-label="Annotations">
	<h2>Annotations</h2>
	<ErrorPanel presenter={layer.errors} />
	{#if tool}<p class="hint">{HINTS[tool]}</p>{/if}

	{#if layer.draft}
		<form
			class="draft"
			onsubmit={(event) => {
				event.preventDefault();
				void layer.save();
			}}
		>
			<label>
				New annotation: {layer.draftLabel}
				<textarea bind:value={layer.note} rows="2" placeholder="Add a note"></textarea>
			</label>
			<button type="submit" disabled={layer.errors.busy}>Save</button>
			<button type="button" onclick={() => layer.cancelDraft()}>Cancel</button>
		</form>
	{/if}

	<label class="toggle"><input type="checkbox" bind:checked={layer.showResolved} /> Show resolved</label>

	<ul>
		{#each layer.items as item (item.annotation.id)}
			<li class:selected={item.annotation.id === layer.selectedId} class:resolved={item.resolved}>
				<button type="button" class="pick" onclick={() => layer.select(item.annotation.id)}>
					<span class="where">{item.label}</span>
					{#if item.older}<span class="badge" data-testid="older-version">Older version</span>{/if}
					{#if item.resolved}<span class="badge">Resolved</span>{/if}
				</button>
				{#if layer.editingId === item.annotation.id}
					<textarea bind:value={layer.editText} rows="2" aria-label="Note"></textarea>
					<button type="button" onclick={() => void layer.saveEdit()}>Save</button>
					<button type="button" onclick={() => layer.cancelEdit()}>Cancel</button>
				{:else}
					<p class="note">{item.text}</p>
					<span class="author">{item.annotation.authorId}</span>
					{@render actions(item)}
				{/if}
			</li>
		{:else}
			<li class="empty">No annotations.</li>
		{/each}
	</ul>
</section>

<style>
	h2 {
		font-size: 1rem;
		margin: 0 0 0.5rem;
	}
	.hint,
	.author {
		color: var(--color-text-muted);
		font-size: 0.875rem;
	}
	ul {
		list-style: none;
		padding: 0;
	}
	li {
		border-bottom: 1px solid var(--color-border);
		padding: 0.5rem 0;
	}
	li.selected {
		background: var(--color-highlight);
	}
	li.resolved .note {
		color: var(--color-text-muted);
	}
	.pick {
		border: none;
		background: none;
		padding: 0;
		cursor: pointer;
		font: inherit;
	}
	.badge {
		margin-left: 0.5rem;
		padding: 0 0.25rem;
		border: 1px solid var(--color-text-muted);
		border-radius: 0.25rem;
		font-size: 0.75rem;
	}
	.note {
		margin: 0.25rem 0;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}
	textarea {
		display: block;
		width: 100%;
	}
</style>
