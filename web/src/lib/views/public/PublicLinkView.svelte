<script lang="ts">
	import type { PublicLinkVM, PublicNode } from '$lib/viewmodels/public/PublicLinkVM.svelte';
	import { formatDate, formatSize } from '../drive/driveFormat';
	import ErrorPanel from '../ErrorPanel.svelte';
	import PublicPasswordPrompt from './PublicPasswordPrompt.svelte';

	/** A share link's page: the password prompt, the linked file, or the linked folder's contents. */
	let { vm }: { vm: PublicLinkVM } = $props();
</script>

{#snippet download(node: PublicNode)}
	<button type="button" aria-label={`Download ${node.name}`} disabled={!vm.canDownload || vm.actions.busy} onclick={() => void vm.download(node)}
		>Download</button
	>
{/snippet}

{#if vm.passwordRequired}
	<PublicPasswordPrompt rejected={vm.passwordRejected} busy={vm.errors.busy} onSubmit={(password) => void vm.submitPassword(password)} />
{:else if vm.share}
	{@const share = vm.share}
	<section data-testid="share-link">
		<h1>Shared with you</h1>
		<ErrorPanel presenter={vm.actions} />
		{#if vm.path.length > 1}
			<nav aria-label="Folder path">
				<ol class="path">
					{#each vm.path as folder, index (folder.id)}
						<li>
							{#if index < vm.path.length - 1}
								<button type="button" class="link" onclick={() => void vm.openAncestor(index)}>{folder.name}</button>
							{:else}
								<span aria-current="page">{folder.name}</span>
							{/if}
						</li>
					{/each}
				</ol>
			</nav>
		{/if}
		<h2>{share.node.name}</h2>
		{#if share.downloadsLeft != null}
			<p class="note">
				{vm.canDownload ? `${share.downloadsLeft} downloads left on this link.` : 'This link has no downloads left.'}
			</p>
		{/if}

		{#if share.node.kind === 'folder'}
			{#if vm.children.length === 0}
				<p class="note">This folder is empty.</p>
			{:else}
				<ul class="children">
					{#each vm.children as child (child.id)}
						<li>
							{#if child.kind === 'folder'}
								<button type="button" class="link" onclick={() => void vm.openFolder(child)}>📁 {child.name}</button>
							{:else}
								<span class="name">📄 {child.name}</span>
								<span class="note">{formatSize(child.size)}</span>
								{@render download(child)}
							{/if}
						</li>
					{/each}
				</ul>
				{#if vm.nextPageToken}
					<button type="button" onclick={() => void vm.loadMore()}>Load more</button>
				{/if}
			{/if}
		{:else}
			<dl class="details">
				<dt>Type</dt>
				<dd>{share.node.mimeType ?? 'Unknown'}</dd>
				<dt>Size</dt>
				<dd>{formatSize(share.node.size)}</dd>
				<dt>Modified</dt>
				<dd>{formatDate(share.node.modifiedAt)}</dd>
			</dl>
			{@render download(share.node)}
		{/if}
	</section>
{/if}

<style>
	.path {
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem;
		list-style: none;
		padding: 0;
	}
	.path li:not(:last-child)::after {
		content: '/';
		margin-left: 0.25rem;
	}
	.link {
		border: none;
		background: none;
		color: #1a73e8;
		cursor: pointer;
		padding: 0;
		font: inherit;
	}
	.children {
		list-style: none;
		padding: 0;
	}
	.children li {
		display: flex;
		gap: 0.75rem;
		align-items: center;
		padding: 0.25rem 0;
		border-bottom: 1px solid #eee;
	}
	.name {
		flex: 1;
		overflow-wrap: anywhere;
	}
	.note {
		color: #555;
	}
	.details {
		display: grid;
		grid-template-columns: max-content 1fr;
		gap: 0.25rem 1rem;
	}
	.details dd {
		margin: 0;
	}
	h2 {
		overflow-wrap: anywhere;
	}
</style>
