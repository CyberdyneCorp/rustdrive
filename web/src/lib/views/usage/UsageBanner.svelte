<script lang="ts">
	import type { UsageVM } from '$lib/viewmodels/usage/UsageVM.svelte';
	import IconButton from '../ui/IconButton.svelte';
	import Icon from '../ui/Icon.svelte';
	import { warningText } from './usageText';

	/** The storage warning: dismissible for the session below 100 %, permanent at 100 %. */
	let { usage }: { usage: UsageVM } = $props();
</script>

{#if usage.banner}
	{@const banner = usage.banner}
	<div class={['usage-banner', 'callout', banner.band === 80 ? 'callout-warning' : 'callout-danger']} role="alert" data-testid="usage-banner">
		<Icon name="alert" />
		<p>{warningText(banner)}</p>
		{#if !banner.permanent}
			<IconButton label="Dismiss storage warning" icon="close" size="sm" onclick={() => usage.dismiss()} />
		{/if}
	</div>
{/if}

<style>
	.usage-banner {
		display: flex;
		align-items: center;
		gap: var(--space-3);
		margin-bottom: var(--space-4);
	}
	.usage-banner > p {
		flex: 1;
		margin: 0;
	}
</style>
