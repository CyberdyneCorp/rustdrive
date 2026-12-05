<script lang="ts">
	import type { FileLabelsVM } from '$lib/viewmodels/labels/FileLabelsVM.svelte';
	import FileLabels from './FileLabels.svelte';

	interface Props {
		vm: FileLabelsVM;
		fileName: string;
		onClose: () => void;
	}

	let { vm, fileName, onClose }: Props = $props();
</script>

<aside class="labels-panel" aria-label={`Labels of ${fileName}`}>
	<header>
		<h2>Labels of {fileName}</h2>
		<button type="button" onclick={onClose}>Close</button>
	</header>
	<FileLabels {vm} />
</aside>

<style>
	.labels-panel {
		min-width: 16rem;
		max-width: 22rem;
		border-left: 1px solid #ddd;
		padding-left: 1rem;
	}
	header {
		display: flex;
		justify-content: space-between;
		align-items: baseline;
		gap: 0.5rem;
	}
	h2 {
		font-size: 1rem;
		overflow-wrap: anywhere;
	}
</style>
