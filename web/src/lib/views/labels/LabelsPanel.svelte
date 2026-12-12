<script lang="ts">
	import type { FileLabelsVM } from '$lib/viewmodels/labels/FileLabelsVM.svelte';
	import Panel from '../ui/Panel.svelte';
	import FileLabels from './FileLabels.svelte';

	interface Props {
		vm: FileLabelsVM;
		fileName: string;
		onClose: () => void;
	}

	let { vm, fileName, onClose }: Props = $props();
</script>

<Panel label={`Labels of ${fileName}`} title={`Labels of ${fileName}`} icon="tag" {onClose}>
	<FileLabels {vm} />
</Panel>
