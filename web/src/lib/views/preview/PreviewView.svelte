<script lang="ts">
	import { resolve } from '$app/paths';
	import type { FileLabelsVM } from '$lib/viewmodels/labels/FileLabelsVM.svelte';
	import type { NoPreviewReason, PreviewVM } from '$lib/viewmodels/preview/PreviewVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import FileLabels from '../labels/FileLabels.svelte';
	import { formatDate, formatSize } from '../drive/driveFormat';
	import MarkdownView from './MarkdownView.svelte';
	import PdfView from './PdfView.svelte';

	interface Props {
		vm: PreviewVM;
		driveId: string;
		/** The file's label chips, with attach and detach. */
		labels?: FileLabelsVM;
	}

	let { vm, driveId, labels }: Props = $props();

	/** "Back" goes to the file's folder, or to the drive until the file is known. */
	const backHref = $derived(
		vm.file?.parentId
			? resolve('/drives/[driveId]/folders/[folderId]', { driveId, folderId: vm.file.parentId })
			: resolve('/drives/[driveId]', { driveId })
	);

	const NO_PREVIEW: Record<NoPreviewReason, string> = {
		unsupported: 'There is no preview for this type of file.',
		tooLarge: 'This file is too large to preview.',
		unreadable: 'This file could not be read for a preview.'
	};
</script>

<section class="preview" aria-label="File preview">
	<header>
		<a href={backHref}>Back</a>
		{#if vm.file}
			<h1 class="file-name">{vm.file.name}</h1>
			<span class="details">{formatSize(vm.file.size)} · {formatDate(vm.file.modifiedAt)}</span>
			<button type="button" onclick={() => void vm.download()}>Download</button>
		{/if}
	</header>
	{#if labels && vm.file}<FileLabels vm={labels} />{/if}
	<ErrorPanel presenter={vm.errors} />
	{#if vm.notFound}
		<p>This file does not exist, or you do not have access to it.</p>
	{:else if vm.content === null}
		{#if vm.loading}<p aria-live="polite">Loading preview…</p>{/if}
	{:else if vm.content.kind === 'image'}
		<img class="media" src={vm.content.url} alt={vm.file?.name ?? ''} data-testid="preview-image" />
	{:else if vm.content.kind === 'audio'}
		<audio controls src={vm.content.url} data-testid="preview-audio"></audio>
	{:else if vm.content.kind === 'video'}
		<!-- File content has no captions to offer. -->
		<!-- svelte-ignore a11y_media_has_caption -->
		<video class="media" controls src={vm.content.url} data-testid="preview-video"></video>
	{:else if vm.content.kind === 'text'}
		<pre class="text" data-testid="preview-text">{vm.content.text}</pre>
	{:else if vm.content.kind === 'markdown'}
		<MarkdownView html={vm.content.html} />
	{:else if vm.content.kind === 'pdf'}
		<PdfView {vm} />
	{:else}
		<p data-testid="preview-none">{NO_PREVIEW[vm.content.reason]}</p>
	{/if}
</section>

<style>
	header {
		display: flex;
		flex-wrap: wrap;
		gap: 0.75rem;
		align-items: baseline;
		margin-bottom: 1rem;
	}
	.file-name {
		font-size: 1.25rem;
		margin: 0;
		overflow-wrap: anywhere;
	}
	.details {
		color: #666;
	}
	.media {
		max-width: 100%;
		max-height: 80vh;
	}
	.text {
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		background: #f6f8fa;
		padding: 0.75rem;
	}
</style>
