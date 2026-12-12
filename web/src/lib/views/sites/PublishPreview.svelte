<script lang="ts">
	import { formatAr } from '$lib/models/credits/types';
	import type { SitePreview } from '$lib/models/sites/types';
	import type { PublishDialogVM } from '$lib/viewmodels/sites/PublishDialogVM.svelte';
	import { formatSize } from '../drive/driveFormat';
	import SiteUrl from './SiteUrl.svelte';
	import { targetLabel } from './sitesText';

	/** The server's preview, as sent: what becomes public, then the confirmation (typed slug for Arweave). */
	let { vm, preview }: { vm: PublishDialogVM; preview: SitePreview } = $props();
</script>

<section class="preview" aria-label="Preview">
	<dl>
		<dt>Target</dt>
		<dd>{targetLabel(preview.target)}</dd>
		<dt>Files</dt>
		<dd data-testid="preview-files">{preview.fileCount} ({formatSize(preview.totalBytes)})</dd>
		<dt>Left out</dt>
		<dd data-testid="preview-skipped">{preview.skipped} (trashed files, shortcuts and names no URL can carry)</dd>
		<dt>Address</dt>
		<dd><SiteUrl url={preview.url} /></dd>
		{#if preview.cost}
			<dt>Cost</dt>
			<dd data-testid="preview-cost">{formatAr(preview.cost)} AR, reserved from the credits when you confirm</dd>
		{/if}
	</dl>
	<p class="notice" role="note">{preview.notice}</p>
	{#if preview.permanent}
		<p class="permanent" role="note">This cannot be undone: Arweave keeps the files public for good.</p>
	{/if}
	{#if vm.needsTypedSlug}
		<label>
			Type <strong>{preview.slug}</strong> to confirm
			<input type="text" autocomplete="off" spellcheck="false" bind:value={vm.typedSlug} />
		</label>
	{/if}
	<button type="button" class="confirm" disabled={!vm.canConfirm} onclick={() => void vm.confirm()}>
		{preview.permanent ? 'Publish permanently' : 'Publish'}
	</button>
</section>

<style>
	.preview {
		margin-top: 1rem;
		border-top: 1px solid var(--color-border);
		padding-top: 0.75rem;
	}
	dl {
		display: grid;
		grid-template-columns: max-content 1fr;
		gap: 0.25rem 0.75rem;
		margin: 0;
	}
	dt {
		font-weight: 600;
	}
	dd {
		margin: 0;
	}
	.notice,
	.permanent {
		border-left: 3px solid var(--color-warning);
		padding-left: 0.5rem;
	}
	.permanent {
		border-color: var(--color-danger);
		font-weight: 600;
	}
	label {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		margin-bottom: 0.5rem;
	}
</style>
