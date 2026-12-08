<script lang="ts">
	import type { Site } from '$lib/models/sites/types';
	import SiteUrl from './SiteUrl.svelte';

	/** What a confirmed publish returned: live now (Rustdrive target) or building, and the DNSLink record to create. */
	let { site, onClose }: { site: Site; onClose: () => void } = $props();
</script>

<div class="result">
	<p role="status">
		{site.state === 'building' ? `Building ${site.slug}: it goes live once the upload finishes.` : `${site.slug} is published.`}
	</p>
	<p>Address: <SiteUrl url={site.url} /></p>
	{#if site.dnslinkRecord}
		<p>Create this DNS record for {site.customDomain}:</p>
		<code class="record">{site.dnslinkRecord}</code>
	{/if}
	<button type="button" onclick={onClose}>Done</button>
</div>

<style>
	.result {
		margin-top: 0.75rem;
	}
	.record {
		display: block;
		overflow-wrap: anywhere;
		margin-bottom: 0.75rem;
	}
</style>
