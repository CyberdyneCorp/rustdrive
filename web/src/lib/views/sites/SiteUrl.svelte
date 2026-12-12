<script lang="ts">
	import { isWebUrl } from './sitesText';

	/** A site's public address: a link for `https:`, text for `ipns://` and `ar://`, a hint while unknown. */
	let { url }: { url: string } = $props();
</script>

{#if !url}
	<span class="pending">Known once built</span>
{:else if isWebUrl(url)}
	<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the site's public address, outside the app -->
	<a href={url} target="_blank" rel="noopener noreferrer">{url}</a>
{:else}
	<code>{url}</code>
{/if}

<style>
	a,
	code {
		overflow-wrap: anywhere;
	}
	.pending {
		color: var(--color-text-muted);
	}
</style>
