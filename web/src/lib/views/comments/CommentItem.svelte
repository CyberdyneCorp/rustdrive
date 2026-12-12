<script lang="ts">
	import type { Comment } from '$lib/models/comments/types';
	import type { CommentsVM } from '$lib/viewmodels/comments/CommentsVM.svelte';
	import { formatDate } from '../drive/driveFormat';
	import CommentComposer from './CommentComposer.svelte';

	/** One comment: its author, its Markdown body, and edit and delete for its author. */
	let { vm, comment }: { vm: CommentsVM; comment: Comment } = $props();
</script>

<article class="comment" data-testid="comment">
	<header>
		<span class="author">{comment.authorId}</span>
		<time datetime={comment.createdAt}>{formatDate(comment.createdAt)}</time>
		{#if comment.editedAt}<span class="edited">(edited)</span>{/if}
	</header>
	{#if comment.deleted}
		<p class="deleted">This comment was deleted.</p>
	{:else if vm.editingId === comment.id}
		<CommentComposer
			composer={vm.edit}
			label="Edit comment"
			submitLabel="Save"
			busy={vm.errors.busy}
			onsubmit={() => void vm.saveEdit()}
			oncancel={() => vm.cancelEdit()}
		/>
	{:else}
		<div class="body">
			<!-- eslint-disable-next-line svelte/no-at-html-tags -- vm.html is renderMarkdown output: raw HTML off -->
			{@html vm.html(comment)}
		</div>
		{#if vm.canEdit(comment)}
			<button type="button" onclick={() => vm.startEdit(comment)}>Edit</button>
			<button type="button" onclick={() => void vm.remove(comment)}>Delete</button>
		{/if}
	{/if}
</article>

<style>
	header {
		display: flex;
		gap: 0.5rem;
		font-size: 0.875rem;
		color: var(--color-text-muted);
	}
	.author {
		font-weight: 600;
		color: var(--color-text);
	}
	.deleted {
		color: var(--color-text-muted);
		font-style: italic;
	}
	.body {
		overflow-wrap: anywhere;
	}
	.body :global(p) {
		margin: 0.25rem 0;
	}
</style>
