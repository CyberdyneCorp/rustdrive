<script lang="ts">
	import type { DriveFile } from '$lib/models/drive/types';
	import { fileIcon, fileType } from './fileType';
	import Icon from './Icon.svelte';

	/** The icon of an entry, colored by its type: the one place that maps a type to its color. */
	interface Props {
		file: Pick<DriveFile, 'kind' | 'name' | 'mimeType'>;
		size?: number;
	}

	let { file, size = 20 }: Props = $props();

	const type = $derived(fileType(file));
</script>

<span class={['type-icon', `type-${type}`]} data-type={type}><Icon name={fileIcon(type)} {size} /></span>

<style>
	.type-icon {
		--type-color: var(--color-file-other);
		display: inline-grid;
		place-items: center;
		flex: none;
		color: var(--type-color);
	}
	.type-folder {
		--type-color: var(--color-file-folder);
	}
	.type-document {
		--type-color: var(--color-file-document);
	}
	.type-pdf {
		--type-color: var(--color-file-pdf);
	}
	.type-image {
		--type-color: var(--color-file-image);
	}
	.type-audio {
		--type-color: var(--color-file-audio);
	}
	.type-video {
		--type-color: var(--color-file-video);
	}
	.type-archive {
		--type-color: var(--color-file-archive);
	}
	.type-code {
		--type-color: var(--color-file-code);
	}
	.type-folder :global(.icon) {
		fill: color-mix(in srgb, var(--type-color) 22%, transparent);
	}
</style>
