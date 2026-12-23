<script lang="ts">
	import Button from './Button.svelte';
	import Icon from './Icon.svelte';
	import IconButton from './IconButton.svelte';
	import type { IconName } from './icons';

	/** A short notice in the bottom corner, announced politely; the owner decides when it goes. */
	interface Props {
		message: string;
		tone?: 'success' | 'info' | 'danger';
		/** One thing to do about it, such as Undo. */
		action?: { label: string; onSelect: () => void };
		onDismiss?: () => void;
	}

	let { message, tone = 'info', action, onDismiss }: Props = $props();

	const ICON: Record<NonNullable<Props['tone']>, IconName> = { success: 'check', info: 'info', danger: 'alert' };
</script>

<div class={['toast', tone]} role="status" aria-live="polite">
	<span class="mark"><Icon name={ICON[tone]} /></span>
	<span class="message">{message}</span>
	{#if action}<Button size="sm" variant="ghost" onclick={action.onSelect}>{action.label}</Button>{/if}
	{#if onDismiss}<IconButton label="Dismiss" icon="close" size="sm" onclick={onDismiss} />{/if}
</div>

<style>
	.toast {
		position: fixed;
		right: var(--space-5);
		bottom: var(--space-5);
		z-index: 50;
		display: flex;
		align-items: center;
		gap: var(--space-3);
		max-width: min(26rem, calc(100vw - 2 * var(--space-5)));
		padding: var(--space-3) var(--space-3) var(--space-3) var(--space-4);
		color: var(--color-text);
		background: var(--color-surface-raised);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
		box-shadow: var(--shadow-md);
		animation: rise var(--duration) ease-out;
	}
	.mark {
		display: inline-flex;
		color: var(--color-accent);
	}
	.success .mark {
		color: var(--color-success);
	}
	.danger .mark {
		color: var(--color-danger);
	}
	.message {
		flex: 1;
		min-width: 0;
		overflow-wrap: anywhere;
	}
	@keyframes rise {
		from {
			opacity: 0;
			transform: translateY(0.5rem);
		}
	}
</style>
