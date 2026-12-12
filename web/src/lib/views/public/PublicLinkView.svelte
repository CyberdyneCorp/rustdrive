<script lang="ts">
	import type { PublicLinkVM, PublicNode } from '$lib/viewmodels/public/PublicLinkVM.svelte';
	import { formatDate, formatSize } from '../drive/driveFormat';
	import ErrorPanel from '../ErrorPanel.svelte';
	import PublicPasswordPrompt from './PublicPasswordPrompt.svelte';

	/** A share link's page: the password prompt, the linked file, or the linked folder's contents. */
	let { vm }: { vm: PublicLinkVM } = $props();
	import EmptyState from '../ui/EmptyState.svelte';
	import { fileIcon, fileType } from '../ui/fileType';
	import Icon from '../ui/Icon.svelte';
</script>

{#snippet download(node: PublicNode)}
	<button type="button" class="button-primary button-sm" aria-label={`Download ${node.name}`} disabled={!vm.canDownload || vm.actions.busy} onclick={() => void vm.download(node)}
		>Download</button
	>
{/snippet}

{#if vm.passwordRequired}
	<PublicPasswordPrompt rejected={vm.passwordRejected} busy={vm.errors.busy} onSubmit={(password) => void vm.submitPassword(password)} />
{:else if vm.share}
	{@const share = vm.share}
	<section class="share card" data-testid="share-link">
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
				<EmptyState icon="folder" title="This folder is empty." />
			{:else}
				<ul class="children">
					{#each vm.children as child (child.id)}
						<li>
							{#if child.kind === 'folder'}
								<span class="type folder"><Icon name="folder" size={20} /></span>
								<button type="button" class="link name" onclick={() => void vm.openFolder(child)}>{child.name}</button>
							{:else}
								<span class={['type', fileType(child)]}><Icon name={fileIcon(fileType(child))} size={20} /></span>
								<span class="name">{child.name}</span>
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
	.share {
		padding: var(--space-6) var(--space-7);
	}
	h1 {
		font-size: var(--text-sm);
		font-weight: 600;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		color: var(--color-text-muted);
		margin: 0 0 var(--space-2);
	}
	h2 {
		margin: 0 0 var(--space-4);
		font-size: var(--text-xl);
		overflow-wrap: anywhere;
	}
	.path {
		display: flex;
		flex-wrap: wrap;
		gap: var(--space-1);
		list-style: none;
		padding: 0;
		margin: 0 0 var(--space-2);
		color: var(--color-text-muted);
	}
	.path li:not(:last-child)::after {
		content: '/';
		margin-left: var(--space-1);
	}
	.link {
		min-height: auto;
		border: none;
		background: none;
		box-shadow: none;
		color: var(--color-accent);
		padding: 0;
		font: inherit;
	}
	.link:hover:not(:disabled) {
		background: none;
		text-decoration: underline;
	}
	.children {
		list-style: none;
		padding: 0;
		margin: 0;
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
	}
	.children li {
		display: flex;
		gap: var(--space-3);
		align-items: center;
		padding: var(--space-2) var(--space-4);
		border-bottom: 1px solid var(--color-border);
	}
	.children li:last-child {
		border-bottom: none;
	}
	.type {
		display: inline-flex;
		color: var(--color-file-other);
	}
	.type.folder {
		color: var(--color-file-folder);
	}
	.type.document {
		color: var(--color-file-document);
	}
	.type.pdf {
		color: var(--color-file-pdf);
	}
	.type.image {
		color: var(--color-file-image);
	}
	.name {
		flex: 1;
		font-weight: 550;
		text-align: left;
		justify-content: flex-start;
		overflow-wrap: anywhere;
	}
	.note {
		color: var(--color-text-muted);
	}
	.details {
		display: grid;
		grid-template-columns: max-content 1fr;
		gap: var(--space-2) var(--space-6);
		margin: 0 0 var(--space-5);
	}
	.details dd {
		margin: 0;
	}
</style>
