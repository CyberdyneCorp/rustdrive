<script lang="ts">
	import { resolve } from '$app/paths';
	import type { SharedItem } from '$lib/models/sharing/SharingApi';
	import type { SharedWithMeVM } from '$lib/viewmodels/sharedWithMe/SharedWithMeVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate } from '../drive/driveFormat';
	import { ROLE_LABELS, SUBJECT_TYPE_LABELS } from '../share/shareText';
	import Badge from '../ui/Badge.svelte';
	import EmptyState from '../ui/EmptyState.svelte';
	import { fileIcon, fileType } from '../ui/fileType';
	import Icon from '../ui/Icon.svelte';
	import IconButton from '../ui/IconButton.svelte';
	let { vm }: { vm: SharedWithMeVM } = $props();

	function sharer(item: SharedItem): string {
		if (item.sharedBy) return item.sharedBy;
		return item.via === 'user' ? 'Unknown' : `Your ${SUBJECT_TYPE_LABELS[item.via].toLowerCase()}`;
	}
</script>

<header class="page-header">
	<div>
		<h1>Shared with me</h1>
		<p>Files and folders other people gave you access to.</p>
	</div>
</header>
<ErrorPanel presenter={vm.errors} />
{#if vm.loaded && vm.items.length === 0}
	<div class="table-card">
		<EmptyState icon="users" title="Nothing has been shared with you yet." hint="When someone shares a file or folder with you, it shows up here." />
	</div>
{:else if vm.items.length > 0}
	<div class="table-card">
	<table class="shared">
		<thead>
			<tr>
				<th>Name</th>
				<th>Shared by</th>
				<th>Your role</th>
				<th>Shared</th>
				<th><span class="visually-hidden">Actions</span></th>
			</tr>
		</thead>
		<tbody>
			{#each vm.items as item (item.file.id)}
				<tr data-testid="shared-item">
					<td>
						<span class="name">
							<span class={['type', fileType(item.file)]}><Icon name={fileIcon(fileType(item.file))} size={20} /></span>
							{#if item.file.kind === 'folder'}
								<a href={resolve('/drives/[driveId]/folders/[folderId]', { driveId: item.file.driveId, folderId: item.file.id })}
									>{item.file.name}</a
								>
							{:else}
								<span>{item.file.name}</span>
							{/if}
						</span>
					</td>
					<td>{sharer(item)}</td>
					<td><Badge tone="accent">{ROLE_LABELS[item.role]}</Badge></td>
					<td>{formatDate(item.sharedAt)}</td>
					<td class="end">
						{#if item.file.kind === 'file'}
							<IconButton label={`Download ${item.file.name}`} icon="download" onclick={() => void vm.download(item)} />
						{/if}
					</td>
				</tr>
			{/each}
		</tbody>
	</table>
	</div>
	{#if vm.truncated}
		<p class="hint">Some items shared with your groups or organization are not listed.</p>
	{/if}
	{#if vm.nextPageToken}
		<div class="more"><button type="button" onclick={() => void vm.loadMore()}>Load more</button></div>
	{/if}
{/if}

<style>
	.name {
		display: inline-flex;
		align-items: center;
		gap: var(--space-3);
		font-weight: 550;
	}
	.name a {
		color: var(--color-text);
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
	.end {
		text-align: right;
	}
	.more {
		display: flex;
		justify-content: center;
		margin-top: var(--space-4);
	}
	.empty,
	.hint {
		color: var(--color-text-muted);
	}
</style>
