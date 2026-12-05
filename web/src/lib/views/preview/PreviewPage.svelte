<script lang="ts">
	import { untrack } from 'svelte';
	import { services } from '$lib/di';
	import { browserObjectUrls } from '$lib/models/preview/content';
	import { FileLabelsVM } from '$lib/viewmodels/labels/FileLabelsVM.svelte';
	import { PreviewVM } from '$lib/viewmodels/preview/PreviewVM.svelte';
	import PreviewView from './PreviewView.svelte';

	/** Wires the preview screen; the route only passes the URL parameters. */
	let { driveId, fileId }: { driveId: string; fileId: string } = $props();

	const app = services();
	const vm = new PreviewVM({
		files: app.drives,
		content: app.preview.content,
		downloader: app.downloads,
		objectUrls: browserObjectUrls,
		loadPdf: app.preview.loadPdf
	});
	const labels = new FileLabelsVM({ labels: app.labels });

	// Open the file named by the URL, again on every navigation; release it on leaving.
	$effect(() => {
		const id = fileId;
		untrack(() => {
			void vm.open(id);
			void labels.open(id);
		});
	});
	$effect(() => () => vm.close());
	$effect(() => untrack(() => vm.follow(app.changes)));
</script>

<PreviewView {vm} {driveId} {labels} />
