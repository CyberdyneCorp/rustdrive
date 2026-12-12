<script lang="ts">
	import { ICONS, type IconName } from './icons';

	/** A decorative icon: hidden from assistive technology, so its control carries the name. */
	interface Props {
		name: IconName;
		size?: number;
		/** Fills the shape too (a set star). */
		filled?: boolean;
		class?: string;
	}

	let { name, size = 18, filled = false, class: className = '' }: Props = $props();
</script>

<svg
	class={['icon', className]}
	class:filled
	width={size}
	height={size}
	viewBox="0 0 24 24"
	fill="none"
	stroke="currentColor"
	stroke-width="1.75"
	stroke-linecap="round"
	stroke-linejoin="round"
	aria-hidden="true"
	focusable="false"
	data-icon={name}
>
	{#each ICONS[name] as d, index (index)}<path {d} />{/each}
</svg>

<style>
	.icon {
		flex: none;
		display: inline-block;
		vertical-align: middle;
	}
	.filled {
		fill: currentColor;
	}
</style>
