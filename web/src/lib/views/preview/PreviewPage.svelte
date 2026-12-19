<script lang="ts">
	import { untrack } from 'svelte';
	import { services } from '$lib/di';
	import { httpMentionReaders } from '$lib/models/comments/httpMentionReaders';
	import { browserObjectUrls } from '$lib/models/preview/content';
	import { toolFor } from '$lib/viewmodels/annotations/anchors';
	import { AnnotationLayerVM } from '$lib/viewmodels/annotations/AnnotationLayerVM.svelte';
	import { CommentsVM } from '$lib/viewmodels/comments/CommentsVM.svelte';
	import { FileLabelsVM } from '$lib/viewmodels/labels/FileLabelsVM.svelte';
	import { PreviewVM } from '$lib/viewmodels/preview/PreviewVM.svelte';
	import FileMetadata from '../metadata/FileMetadata.svelte';
	import AnnotationList from '../annotations/AnnotationList.svelte';
	import CommentsPanel from '../comments/CommentsPanel.svelte';
	import StoragePanel from '../storage/StoragePanel.svelte';
	import PreviewView from './PreviewView.svelte';

	/** Wires the preview screen; the route only passes the URL parameters. */
	let { driveId, fileId }: { driveId: string; fileId: string } = $props();

	const app = services();
	const me = app.auth.user?.subject ?? null;
	const vm = new PreviewVM({
		files: app.drives,
		content: app.preview.content,
		downloader: app.downloads,
		objectUrls: browserObjectUrls,
		loadPdf: app.preview.loadPdf,
		thumbnails: app.thumbnails
	});
	const layer = new AnnotationLayerVM({ annotations: app.annotations, me });
	const comments = new CommentsVM({
		comments: app.comments,
		readers: httpMentionReaders(app.sharing, app.api),
		me
	});
	const labels = new FileLabelsVM({ labels: app.labels });

	// Open the file named by the URL, again on every navigation; release it on leaving.
	$effect(() => {
		const id = fileId;
		untrack(() => {
			void vm.open(id);
			void layer.open(id);
			void comments.open(id);
			void labels.open(id);
		});
	});
	// Mentions are offered from the drive the loaded file is in, never the one the URL names.
	const fileDrive = $derived(vm.file?.id === fileId ? vm.file.driveId : null);
	$effect(() => {
		const drive = fileDrive;
		if (drive) untrack(() => void comments.loadReaders(drive));
	});
	$effect(() => () => {
		vm.close();
		layer.close();
		comments.close();
	});
	$effect(() => untrack(() => vm.follow(app.changes)));
	$effect(() => untrack(() => layer.follow(app.changes)));
	$effect(() => untrack(() => comments.follow(app.changes)));
</script>

<div class="preview-page">
	<PreviewView {vm} {driveId} {layer} {labels} />
	{#if vm.file && !vm.notFound}
		<aside class="notes">
			<div class="card"><AnnotationList {layer} tool={toolFor(vm.content?.kind)} /></div>
			<div class="card"><CommentsPanel vm={comments} /></div>
			<div class="card"><FileMetadata {fileId} {driveId} /></div>
			<StoragePanel {fileId} />
		</aside>
	{/if}
</div>

<style>
	.preview-page {
		display: grid;
		grid-template-columns: minmax(0, 1fr) minmax(16rem, 22rem);
		gap: var(--space-6);
		align-items: start;
	}
	.notes {
		display: flex;
		flex-direction: column;
		gap: var(--space-4);
		min-width: 0;
	}
	.notes .card {
		padding: var(--space-3) var(--space-4);
	}
	.notes .card :global(h2) {
		margin-top: var(--space-1);
		font-size: var(--text-md);
	}
	@media (max-width: 60rem) {
		.preview-page {
			grid-template-columns: minmax(0, 1fr);
		}
	}
</style>
