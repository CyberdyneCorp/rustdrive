<script lang="ts">
	import type { CommentsVM, ThreadChoice } from '$lib/viewmodels/comments/CommentsVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import CommentComposer from './CommentComposer.svelte';
	import CommentItem from './CommentItem.svelte';

	/** The file's comment threads: start one, reply, resolve and reopen, newest thread first. */
	let { vm }: { vm: CommentsVM } = $props();

	const CHOICES: { value: ThreadChoice; label: string }[] = [
		{ value: 'all', label: 'All threads' },
		{ value: 'open', label: 'Open' },
		{ value: 'resolved', label: 'Resolved' }
	];
</script>

<section class="comments" aria-label="Comments">
	<h2>Comments</h2>
	<ErrorPanel presenter={vm.errors} />
	{#if vm.invalidMentions.length > 0}
		<p role="alert" data-testid="invalid-mentions">
			These people cannot read this file, so they cannot be mentioned: {vm.invalidMentions.join(', ')}.
		</p>
	{/if}

	<CommentComposer
		composer={vm.draft}
		label="New comment"
		submitLabel="Comment"
		busy={vm.errors.busy}
		onsubmit={() => void vm.post()}
	/>

	<label>
		Show
		<select value={vm.filter} onchange={(event) => void vm.setFilter(event.currentTarget.value as ThreadChoice)}>
			{#each CHOICES as choice (choice.value)}
				<option value={choice.value}>{choice.label}</option>
			{/each}
		</select>
	</label>

	{#if vm.notFound}
		<p>This file does not exist, or you do not have access to it.</p>
	{/if}
	<ol class="threads">
		{#each vm.threads as thread (thread.root.id)}
			<li class="thread" class:resolved={thread.resolvedAt !== null} data-testid="thread">
				<CommentItem {vm} comment={thread.root} />
				{#if thread.resolvedBy}<p class="resolution">Resolved by {thread.resolvedBy}</p>{/if}
				<ol class="replies">
					{#each thread.replies as reply (reply.id)}
						<li><CommentItem {vm} comment={reply} /></li>
					{/each}
				</ol>
				{#if vm.replyingTo === thread.root.id}
					<CommentComposer
						composer={vm.reply}
						label="Reply"
						submitLabel="Reply"
						busy={vm.errors.busy}
						onsubmit={() => void vm.sendReply()}
						oncancel={() => vm.cancelReply()}
					/>
				{:else}
					<button type="button" onclick={() => vm.startReply(thread)}>Reply</button>
				{/if}
				<button type="button" onclick={() => void vm.setResolved(thread, thread.resolvedAt === null)}>
					{thread.resolvedAt === null ? 'Resolve' : 'Reopen'}
				</button>
			</li>
		{:else}
			{#if !vm.notFound}<li class="empty">No comments yet.</li>{/if}
		{/each}
	</ol>
	{#if vm.nextPageToken}
		<button type="button" onclick={() => void vm.loadMore()}>More threads</button>
	{/if}
</section>

<style>
	h2 {
		font-size: 1rem;
		margin: 0 0 0.5rem;
	}
	.threads,
	.replies {
		list-style: none;
		padding: 0;
	}
	.thread {
		border-bottom: 1px solid var(--color-border);
		padding: 0.5rem 0;
	}
	.thread.resolved {
		opacity: 0.75;
	}
	.replies {
		margin-left: 1rem;
	}
	.resolution {
		font-size: 0.875rem;
		color: var(--color-text-muted);
	}
</style>
