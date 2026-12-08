<script lang="ts">
	import type { Site } from '$lib/models/sites/types';
	import type { SitesListVM } from '$lib/viewmodels/sites/SitesListVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate } from '../drive/driveFormat';
	import PublishDialogView from './PublishDialogView.svelte';
	import SiteUrl from './SiteUrl.svelte';
	import { stateLabel, targetLabel, unpublishWarning } from './sitesText';

	/** Route `/sites`: published sites with target, address, snapshot date and publisher; republish and unpublish. */
	let { vm }: { vm: SitesListVM } = $props();
	let cancelButton = $state<HTMLButtonElement | null>(null);
	let noticePanel = $state<HTMLElement | null>(null);
	/** The Unpublish button that opened the confirmation: focus returns there on cancel. */
	let opener: HTMLElement | null = null;

	// Moves focus into the unpublish confirmation when it appears, so keyboard users notice it.
	$effect(() => {
		if (vm.confirming) cancelButton?.focus();
	});

	// After an unpublish the row (and its focused button) is gone: focus the notice instead.
	$effect(() => {
		if (vm.notice) noticePanel?.focus();
	});

	function askUnpublish(event: MouseEvent, site: Site) {
		opener = event.currentTarget as HTMLElement;
		vm.askUnpublish(site);
	}

	function cancelUnpublish() {
		vm.cancelUnpublish();
		opener?.focus();
		opener = null;
	}

	function onConfirmKeydown(event: KeyboardEvent) {
		if (event.key !== 'Escape') return;
		event.preventDefault();
		cancelUnpublish();
	}
</script>

<h1>Published sites</h1>
{#if !vm.publishing}
	<ErrorPanel presenter={vm.errors} />
{/if}

{#if vm.notice}
	<div class="notice" role="status" tabindex="-1" bind:this={noticePanel}>
		<p>{vm.notice.slug} was unpublished. {vm.notice.text}</p>
		<button type="button" onclick={() => vm.dismissNotice()}>Dismiss</button>
	</div>
{/if}

{#if vm.confirming}
	<div class="confirm" role="alertdialog" aria-label="Unpublish site" tabindex="-1" onkeydown={onConfirmKeydown}>
		<p>Unpublish {vm.confirming.slug}? {unpublishWarning(vm.confirming)}</p>
		<button type="button" disabled={vm.errors.busy} onclick={() => void vm.confirmUnpublish()}>Unpublish</button>
		<button type="button" bind:this={cancelButton} onclick={cancelUnpublish}>Cancel</button>
	</div>
{/if}

{#if vm.loaded && vm.sites.length === 0 && !vm.nextPageToken}
	<p class="empty">No published sites. Publish a folder from its drive.</p>
{:else if vm.sites.length > 0}
	<table class="sites">
		<thead>
			<tr>
				<th>Site</th>
				<th>Target</th>
				<th>Address</th>
				<th>State</th>
				<th>Snapshot</th>
				<th>Publisher</th>
				<th><span class="visually-hidden">Actions</span></th>
			</tr>
		</thead>
		<tbody>
			{#each vm.sites as site (site.id)}
				<tr data-testid="site">
					<td>{site.slug}</td>
					<td>{targetLabel(site.target)}</td>
					<td><SiteUrl url={site.url} /></td>
					<td>{stateLabel(site.state)}</td>
					<td>{formatDate(site.publishedAt)}</td>
					<td>{site.publishedBy}</td>
					<td class="actions">
						{#if vm.canPublish}
							<button type="button" aria-label={`Republish ${site.slug}`} onclick={() => vm.republish(site)}>Republish</button>
							<button type="button" aria-label={`Unpublish ${site.slug}`} onclick={(event) => askUnpublish(event, site)}>Unpublish</button>
						{/if}
					</td>
				</tr>
			{/each}
		</tbody>
	</table>
{/if}
{#if vm.nextPageToken}
	<button type="button" disabled={vm.errors.busy} onclick={() => void vm.loadMore()}>Load more</button>
{/if}

{#if vm.publishing}
	<PublishDialogView vm={vm.publishing} folderName={vm.publishing.existing?.slug ?? 'site'} onClose={() => vm.closePublish()} />
{/if}

<style>
	.empty {
		color: #555;
	}
	.notice,
	.confirm {
		display: flex;
		gap: 0.5rem;
		align-items: center;
		flex-wrap: wrap;
		border-radius: 4px;
		padding: 0.5rem 0.75rem;
		margin: 0.75rem 0;
	}
	.notice {
		border: 1px solid #2e7d32;
	}
	.confirm {
		border: 1px solid #c62828;
	}
	.notice p,
	.confirm p {
		margin: 0;
		flex-basis: 100%;
	}
	.sites {
		width: 100%;
		border-collapse: collapse;
		margin-top: 0.75rem;
	}
	.sites th,
	.sites td {
		text-align: left;
		padding: 0.25rem 0.5rem;
		border-bottom: 1px solid #eee;
		overflow-wrap: anywhere;
	}
	.actions {
		white-space: nowrap;
	}
	.visually-hidden {
		position: absolute;
		width: 1px;
		height: 1px;
		overflow: hidden;
		clip-path: inset(50%);
	}
</style>
