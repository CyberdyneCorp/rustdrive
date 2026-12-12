<script lang="ts">
	import type { VersionHistoryVM } from '$lib/viewmodels/versions/VersionHistoryVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate, formatSize } from '../drive/driveFormat';
	import Badge from '../ui/Badge.svelte';
	import Button from '../ui/Button.svelte';
	import Panel from '../ui/Panel.svelte';

	interface Props {
		vm: VersionHistoryVM;
		onClose: () => void;
	}

	let { vm, onClose }: Props = $props();
</script>

<Panel label="Version history" title="Versions" subtitle={vm.file?.name} icon="history" {onClose}>
	<ErrorPanel presenter={vm.errors} />
	{#if vm.notFound}
		<p>This file does not exist, or you do not have access to it.</p>
	{:else}
		<ol>
			{#each vm.versions as version (version.id)}
				<li data-testid="version">
					<div class="title">
						<strong>#{version.number}</strong>
						{#if version.current}<Badge tone="success">current</Badge>{/if}
						<span class="meta">{formatSize(version.size)} · {formatDate(version.createdAt)}</span>
					</div>
					<label class="field">
						Label
						<input
							value={version.label ?? ''}
							onchange={(event) => void vm.setLabel(version, event.currentTarget.value)}
						/>
					</label>
					<label class="check">
						<input
							type="checkbox"
							checked={version.keepForever}
							onchange={(event) => void vm.setKeepForever(version, event.currentTarget.checked)}
						/>
						Keep forever
					</label>
					<div class="buttons">
						<Button size="sm" icon="download" onclick={() => void vm.download(version)}>Download</Button>
						{#if !version.current}
							<Button size="sm" onclick={() => void vm.restore(version)}>Restore</Button>
							<Button size="sm" variant="danger" onclick={() => void vm.remove(version)}>Delete</Button>
						{/if}
					</div>
				</li>
			{/each}
		</ol>
		{#if vm.nextPageToken}
			<button type="button" onclick={() => void vm.loadMore()}>Load more</button>
		{/if}
	{/if}
</Panel>

<style>
	ol {
		list-style: none;
		padding: 0;
		margin: 0;
	}
	li {
		display: flex;
		flex-direction: column;
		gap: var(--space-2);
		padding: var(--space-3) 0;
		border-bottom: 1px solid var(--color-border);
	}
	li:first-child {
		padding-top: 0;
	}
	li:last-child {
		border-bottom: none;
	}
	.title {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--space-2);
	}
	.meta {
		font-size: var(--text-sm);
		color: var(--color-text-muted);
	}
	.field {
		display: flex;
		align-items: center;
		gap: var(--space-2);
		font-size: var(--text-sm);
		color: var(--color-text-muted);
	}
	.field input {
		flex: 1;
		min-width: 0;
		min-height: 2rem;
	}
	.check {
		display: inline-flex;
		align-items: center;
		gap: var(--space-2);
		font-size: var(--text-sm);
	}
	.buttons {
		display: flex;
		flex-wrap: wrap;
		gap: var(--space-2);
	}
</style>
