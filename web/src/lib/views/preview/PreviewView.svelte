<script lang="ts">
	import { resolve } from '$app/paths';
	import type { AnnotationLayerVM } from '$lib/viewmodels/annotations/AnnotationLayerVM.svelte';
	import type { FileLabelsVM } from '$lib/viewmodels/labels/FileLabelsVM.svelte';
	import type { NoPreviewReason, PreviewVM } from '$lib/viewmodels/preview/PreviewVM.svelte';
	import AnnotationSurface from '../annotations/AnnotationSurface.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import FileLabels from '../labels/FileLabels.svelte';
	import { formatDate, formatSize } from '../drive/driveFormat';
	import MarkdownView from './MarkdownView.svelte';
	import PdfView from './PdfView.svelte';

	interface Props {
		vm: PreviewVM;
		driveId: string;
		/** Draws the file's annotations over the preview and lets the user add some. */
		layer?: AnnotationLayerVM;
		/** The file's label chips, with attach and detach. */
		labels?: FileLabelsVM;
	}

	let { vm, driveId, layer, labels }: Props = $props();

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
	import { fileIcon, fileType } from '../ui/fileType';
	import Icon from '../ui/Icon.svelte';
	import Spinner from '../ui/Spinner.svelte';
</script>

<section class="preview" aria-label="File preview">
	<header>
		<a class="back button button-ghost" href={backHref}><Icon name="chevron-right" size={16} class="back-icon" />Back</a>
		{#if vm.file}
			{@const type = fileType(vm.file)}
			<span class={['type', type]}><Icon name={fileIcon(type)} size={28} /></span>
			<div class="title">
				<h1 class="file-name">{vm.file.name}</h1>
				<span class="details">{formatSize(vm.file.size)} · {formatDate(vm.file.modifiedAt)}</span>
			</div>
			<button type="button" class="button-primary" onclick={() => void vm.download()}><Icon name="download" />Download</button>
		{/if}
	</header>
	{#if labels && vm.file}<div class="labels"><FileLabels vm={labels} /></div>{/if}
	<ErrorPanel presenter={vm.errors} />
	{#if vm.notFound}
		<p>This file does not exist, or you do not have access to it.</p>
	{:else if vm.content === null}
		{#if vm.loading}<p class="loading" aria-live="polite"><Spinner label="Loading preview" showLabel /></p>{/if}
	{:else if vm.content.kind === 'image'}
		<AnnotationSurface {layer} tool="box">
			<img class="media" src={vm.content.url} alt={vm.file?.name ?? ''} data-testid="preview-image" />
		</AnnotationSurface>
	{:else if vm.content.kind === 'audio'}
		<AnnotationSurface {layer} tool="time">
			<audio controls src={vm.content.url} data-testid="preview-audio"></audio>
		</AnnotationSurface>
	{:else if vm.content.kind === 'video'}
		<AnnotationSurface {layer} tool="time">
			<!-- File content has no captions to offer. -->
			<!-- svelte-ignore a11y_media_has_caption -->
			<video class="media" controls src={vm.content.url} data-testid="preview-video"></video>
		</AnnotationSurface>
	{:else if vm.content.kind === 'text'}
		<AnnotationSurface {layer} tool="text">
			<pre class="text" data-testid="preview-text">{vm.content.text}</pre>
		</AnnotationSurface>
	{:else if vm.content.kind === 'markdown'}
		<AnnotationSurface {layer} tool="text"><MarkdownView html={vm.content.html} /></AnnotationSurface>
	{:else if vm.content.kind === 'pdf'}
		<PdfView {vm} {layer} />
	{:else}
		<p data-testid="preview-none">{NO_PREVIEW[vm.content.reason]}</p>
	{/if}
</section>

<style>
	.preview {
		min-width: 0;
	}
	header {
		display: flex;
		flex-wrap: wrap;
		gap: var(--space-3);
		align-items: center;
		margin-bottom: var(--space-4);
	}
	.back {
		padding-left: var(--space-2);
		color: var(--color-text-muted);
	}
	.back :global(.back-icon) {
		transform: rotate(180deg);
	}
	.type {
		display: grid;
		place-items: center;
		width: 3rem;
		height: 3rem;
		border-radius: var(--radius-md);
		color: var(--color-file-other);
		background: var(--color-surface);
		border: 1px solid var(--color-border);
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
	.type.audio {
		color: var(--color-file-audio);
	}
	.type.video {
		color: var(--color-file-video);
	}
	.type.code {
		color: var(--color-file-code);
	}
	.type.archive {
		color: var(--color-file-archive);
	}
	.title {
		flex: 1;
		min-width: 12rem;
	}
	.file-name {
		font-size: var(--text-xl);
		margin: 0;
		overflow-wrap: anywhere;
	}
	.details {
		font-size: var(--text-sm);
		color: var(--color-text-muted);
	}
	.labels {
		margin-bottom: var(--space-4);
		padding: var(--space-3) var(--space-4);
		background: var(--color-surface);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
	}
	.loading {
		display: flex;
		justify-content: center;
		padding: var(--space-8);
	}
	.media {
		display: block;
		max-width: 100%;
		max-height: 80vh;
		margin: 0 auto;
		border-radius: var(--radius-md);
	}
	.text {
		margin: 0;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		padding: var(--space-5);
		background: var(--color-surface);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
		box-shadow: var(--shadow-sm);
		line-height: 1.6;
	}
</style>
