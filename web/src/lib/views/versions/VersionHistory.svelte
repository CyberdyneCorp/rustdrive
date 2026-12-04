<script lang="ts">
	import type { VersionHistoryVM } from '$lib/viewmodels/versions/VersionHistoryVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate, formatSize } from '../drive/driveFormat';

	interface Props {
		vm: VersionHistoryVM;
		onClose: () => void;
	}

	let { vm, onClose }: Props = $props();
</script>

<aside class="versions" aria-label="Version history">
	<header>
		<h2>Versions{#if vm.file}: <span class="file-name">{vm.file.name}</span>{/if}</h2>
		<button type="button" onclick={onClose}>Close</button>
	</header>
	<ErrorPanel presenter={vm.errors} />
	{#if vm.notFound}
		<p>This file does not exist, or you do not have access to it.</p>
	{:else}
		<ol>
			{#each vm.versions as version (version.id)}
				<li data-testid="version">
					<strong>#{version.number}</strong>
					{#if version.current}<span class="current">current</span>{/if}
					<span>{formatSize(version.size)} · {formatDate(version.createdAt)}</span>
					<label>
						Label
						<input
							value={version.label ?? ''}
							onchange={(event) => void vm.setLabel(version, event.currentTarget.value)}
						/>
					</label>
					<label>
						<input
							type="checkbox"
							checked={version.keepForever}
							onchange={(event) => void vm.setKeepForever(version, event.currentTarget.checked)}
						/>
						Keep forever
					</label>
					<button type="button" onclick={() => void vm.download(version)}>Download</button>
					{#if !version.current}
						<button type="button" onclick={() => void vm.restore(version)}>Restore</button>
						<button type="button" onclick={() => void vm.remove(version)}>Delete</button>
					{/if}
				</li>
			{/each}
		</ol>
		{#if vm.nextPageToken}
			<button type="button" onclick={() => void vm.loadMore()}>Load more</button>
		{/if}
	{/if}
</aside>

<style>
	.versions {
		border-left: 1px solid #ddd;
		padding-left: 1rem;
		min-width: 18rem;
	}
	header {
		display: flex;
		justify-content: space-between;
		align-items: center;
	}
	h2 {
		font-size: 1rem;
	}
	ol {
		list-style: none;
		padding: 0;
	}
	li {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		align-items: center;
		padding: 0.25rem 0;
		border-bottom: 1px solid #eee;
	}
	.current {
		color: #2e7d32;
		font-weight: 600;
	}
	.file-name {
		overflow-wrap: anywhere;
	}
</style>
