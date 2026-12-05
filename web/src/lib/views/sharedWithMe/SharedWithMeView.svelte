<script lang="ts">
	import { resolve } from '$app/paths';
	import type { SharedItem } from '$lib/models/sharing/SharingApi';
	import type { SharedWithMeVM } from '$lib/viewmodels/sharedWithMe/SharedWithMeVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate } from '../drive/driveFormat';
	import { ROLE_LABELS, SUBJECT_TYPE_LABELS } from '../share/shareText';

	let { vm }: { vm: SharedWithMeVM } = $props();

	function sharer(item: SharedItem): string {
		if (item.sharedBy) return item.sharedBy;
		return item.via === 'user' ? 'Unknown' : `Your ${SUBJECT_TYPE_LABELS[item.via].toLowerCase()}`;
	}
</script>

<h1>Shared with me</h1>
<ErrorPanel presenter={vm.errors} />
{#if vm.loaded && vm.items.length === 0}
	<p class="empty">Nothing has been shared with you yet.</p>
{:else if vm.items.length > 0}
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
						{#if item.file.kind === 'folder'}
							<a href={resolve('/drives/[driveId]/folders/[folderId]', { driveId: item.file.driveId, folderId: item.file.id })}
								>📁 {item.file.name}</a
							>
						{:else}
							<span>📄 {item.file.name}</span>
						{/if}
					</td>
					<td>{sharer(item)}</td>
					<td>{ROLE_LABELS[item.role]}</td>
					<td>{formatDate(item.sharedAt)}</td>
					<td>
						{#if item.file.kind === 'file'}
							<button type="button" aria-label={`Download ${item.file.name}`} onclick={() => void vm.download(item)}>Download</button>
						{/if}
					</td>
				</tr>
			{/each}
		</tbody>
	</table>
	{#if vm.truncated}
		<p class="hint">Some items shared with your groups or organization are not listed.</p>
	{/if}
	{#if vm.nextPageToken}
		<button type="button" onclick={() => void vm.loadMore()}>Load more</button>
	{/if}
{/if}

<style>
	.shared {
		width: 100%;
		border-collapse: collapse;
	}
	.shared th,
	.shared td {
		text-align: left;
		padding: 0.25rem 0.5rem;
		border-bottom: 1px solid #eee;
		overflow-wrap: anywhere;
	}
	.empty,
	.hint {
		color: #555;
	}
	.visually-hidden {
		position: absolute;
		width: 1px;
		height: 1px;
		overflow: hidden;
		clip-path: inset(50%);
	}
</style>
