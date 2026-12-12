<script lang="ts">
	import type { Site } from '$lib/models/sites/types';
	import type { SitesListVM } from '$lib/viewmodels/sites/SitesListVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate } from '../drive/driveFormat';
	import PublishDialogView from './PublishDialogView.svelte';
	import SiteUrl from './SiteUrl.svelte';
	import Badge from '../ui/Badge.svelte';
	import EmptyState from '../ui/EmptyState.svelte';
	import { stateLabel, targetLabel, unpublishWarning } from './sitesText';

	const STATE_TONES = { building: 'warning', published: 'success', failed: 'danger', unpublished: 'neutral' } as const;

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

<header class="page-header">
	<div>
		<h1>Published sites</h1>
		<p>Static sites served from drive folders. Publish a folder from its drive.</p>
	</div>
</header>
{#if !vm.publishing}
	<ErrorPanel presenter={vm.errors} />
{/if}

{#if vm.notice}
	<div class="notice callout" role="status" tabindex="-1" bind:this={noticePanel}>
		<p>{vm.notice.slug} was unpublished. {vm.notice.text}</p>
		<button type="button" onclick={() => vm.dismissNotice()}>Dismiss</button>
	</div>
{/if}

{#if vm.confirming}
	<div class="confirm callout callout-danger" role="alertdialog" aria-label="Unpublish site" tabindex="-1" onkeydown={onConfirmKeydown}>
		<p>Unpublish {vm.confirming.slug}? {unpublishWarning(vm.confirming)}</p>
		<button type="button" class="button-danger" disabled={vm.errors.busy} onclick={() => void vm.confirmUnpublish()}>Unpublish</button>
		<button type="button" bind:this={cancelButton} onclick={cancelUnpublish}>Cancel</button>
	</div>
{/if}

{#if vm.loaded && vm.sites.length === 0 && !vm.nextPageToken}
	<div class="table-card">
		<EmptyState icon="sites" title="No published sites." hint="Publish a folder from its drive." />
	</div>
{:else if vm.sites.length > 0}
	<div class="table-card">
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
					<td class="slug">{site.slug}</td>
					<td>{targetLabel(site.target)}</td>
					<td><SiteUrl url={site.url} /></td>
					<td><Badge tone={STATE_TONES[site.state]}>{stateLabel(site.state)}</Badge></td>
					<td>{formatDate(site.publishedAt)}</td>
					<td>{site.publishedBy}</td>
					<td class="actions">
						{#if vm.canPublish}
							<button type="button" class="button-sm" aria-label={`Republish ${site.slug}`} onclick={() => vm.republish(site)}>Republish</button>
							<button type="button" class="button-sm button-danger" aria-label={`Unpublish ${site.slug}`} onclick={(event) => askUnpublish(event, site)}>Unpublish</button>
						{/if}
					</td>
				</tr>
			{/each}
		</tbody>
	</table>
	</div>
{/if}
{#if vm.nextPageToken}
	<div class="more"><button type="button" disabled={vm.errors.busy} onclick={() => void vm.loadMore()}>Load more</button></div>
{/if}

{#if vm.publishing}
	<PublishDialogView vm={vm.publishing} folderName={vm.publishing.existing?.slug ?? 'site'} onClose={() => vm.closePublish()} />
{/if}

<style>
	.notice {
		border-left-color: var(--color-success);
		background: var(--color-success-soft);
	}
	.slug {
		font-weight: 600;
	}
	.more {
		display: flex;
		justify-content: center;
		margin-top: var(--space-4);
	}
</style>
