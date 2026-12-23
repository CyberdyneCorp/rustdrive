<script lang="ts">
	import { untrack } from 'svelte';
	import type { DriveFile } from '$lib/models/drive/types';
	import type { ThumbnailsVM, ThumbnailTarget } from '$lib/viewmodels/thumbnails/ThumbnailsVM.svelte';
	import FileTypeIcon from '../ui/FileTypeIcon.svelte';
	import { visibility } from './visibility';

	/**
	 * A file's thumbnail in place of its type icon, asked for once the box comes near the screen.
	 * The icon stays until the picture has decoded, and comes back if it fails. The picture is
	 * decorative (empty `alt`): the file's name is next to it, so screen readers hear the tile as
	 * before. The parent sizes the box and the picture never changes it, so nothing moves.
	 */
	interface Props {
		file: ThumbnailTarget & Pick<DriveFile, 'kind' | 'name' | 'mimeType'>;
		thumbnails: ThumbnailsVM;
		iconSize?: number;
	}

	let { file, thumbnails, iconSize = 32 }: Props = $props();

	let near = $state(false);
	/** The URL whose picture has decoded. */
	let decoded = $state<string | null>(null);
	const url = $derived(thumbnails.url(file.id));
	const shown = $derived(url !== undefined && decoded === url);

	// Asks again when the file changes while its tile is on screen.
	$effect(() => {
		if (!near) return;
		const target = { id: file.id, hasThumbnail: file.hasThumbnail, modifiedAt: file.modifiedAt };
		untrack(() => thumbnails.show(target));
	});

	function onVisibility(visible: boolean) {
		near = visible;
		if (!visible) thumbnails.hide(file.id);
	}
</script>

<span class="thumbnail" class:shown data-testid="thumbnail" use:visibility={onVisibility}>
	{#if !shown}<FileTypeIcon {file} size={iconSize} />{/if}
	{#if url}<img src={url} alt="" draggable="false" onload={() => (decoded = url)} onerror={() => thumbnails.fail(file.id)} />{/if}
</span>

<style>
	.thumbnail {
		position: relative;
		display: grid;
		place-items: center;
		width: 100%;
		height: 100%;
		overflow: hidden;
		border-radius: inherit;
	}
	img {
		position: absolute;
		inset: 0;
		width: 100%;
		height: 100%;
		object-fit: cover;
		opacity: 0;
	}
	.shown img {
		opacity: 1;
	}
	@media (prefers-reduced-motion: no-preference) {
		img {
			transition: opacity var(--duration) ease;
		}
	}
</style>
