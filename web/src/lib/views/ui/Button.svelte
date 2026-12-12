<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { HTMLButtonAttributes } from 'svelte/elements';
	import Icon from './Icon.svelte';
	import type { IconName } from './icons';

	/** A text button with an optional leading icon; the look comes from the classes in app.css. */
	interface Props extends HTMLButtonAttributes {
		variant?: 'primary' | 'secondary' | 'ghost' | 'danger';
		size?: 'sm' | 'md';
		icon?: IconName;
		children: Snippet;
	}

	let { variant = 'secondary', size = 'md', icon, type = 'button', children, class: className, ...rest }: Props = $props();
</script>

<button {type} class={[`button-${variant}`, size === 'sm' && 'button-sm', className]} {...rest}>
	{#if icon}<Icon name={icon} size={size === 'sm' ? 16 : 18} />{/if}
	{@render children()}
</button>
