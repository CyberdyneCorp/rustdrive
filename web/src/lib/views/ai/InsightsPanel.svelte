<script lang="ts">
	import { tick } from 'svelte';
	import type { Insights } from '$lib/models/ai/types';
	import type { InsightsVM } from '$lib/viewmodels/ai/InsightsVM.svelte';
	import { formatDate } from '../drive/driveFormat';
	import ErrorPanel from '../ErrorPanel.svelte';
	import Button from '../ui/Button.svelte';
	import Spinner from '../ui/Spinner.svelte';
	import { reasonText } from './insightsText';

	/**
	 * The AI insights of the previewed file. What the model wrote is untrusted: it is rendered as
	 * text nodes only, never as HTML or Markdown, and nothing in it becomes a link.
	 */
	let { vm }: { vm: InsightsVM } = $props();

	const id = $props.id();
	let heading = $state<HTMLElement | null>(null);

	/**
	 * Runs an action whose button may go away with it. A focus lost that way goes to the panel's
	 * heading; one the user moved elsewhere meanwhile stays there.
	 */
	async function act(action: () => Promise<void>): Promise<void> {
		await action();
		await tick();
		if (document.activeElement === null || document.activeElement === document.body) heading?.focus();
	}
</script>

{#snippet written(insights: Insights)}
	<p class="origin">Written by AI. May be wrong.</p>
	<h3>Summary</h3>
	<p class="summary" lang={insights.language} dir="auto" data-testid="insights-summary">{insights.summary}</p>
	{#if insights.text}
		<h3 id="{id}-text">Text in the picture</h3>
		<!-- Scrolls, so the keyboard has to reach it. -->
		<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
		<pre class="text" role="region" aria-labelledby="{id}-text" tabindex="0" dir="auto" data-testid="insights-text">{insights.text}</pre>
		<Button size="sm" icon="copy" onclick={() => void vm.copyText()}>Copy text</Button>
		<span class="hint" role="status">{vm.copied ? 'Copied.' : ''}</span>
	{/if}
	{#if vm.suggestions.length > 0}
		<h3 id="{id}-labels">Suggested labels</h3>
		<ul class="suggestions" aria-labelledby="{id}-labels">
			{#each vm.suggestions as label (label.id)}
				<li>
					<span class="name">{label.name}</span>
					{#if vm.canAccept}
						<Button size="sm" icon="check" aria-label={`Accept label ${label.name}`} onclick={() => void act(() => vm.accept(label))}>Accept</Button>
					{/if}
				</li>
			{/each}
		</ul>
	{/if}
	{#if insights.truncated}<p class="hint">Only the beginning of the file was read.</p>{/if}
	{#if insights.outdated}
		<p class="hint">Made by an earlier version of Rustdrive.{vm.canDelete ? ' To have them made again, delete them, then choose Describe.' : ''}</p>
	{/if}
	<p class="hint">Made {formatDate(insights.madeAt)} by {insights.provider} ({insights.models.join(', ')})</p>
	{#if vm.canDelete}
		<Button size="sm" icon="trash" aria-describedby="{id}-delete" disabled={vm.errors.busy} onclick={() => void act(() => vm.remove())}>Delete insights</Button>
		<p class="hint" id="{id}-delete">Deletes them for every file with the same content. The file and its labels stay.</p>
	{/if}
{/snippet}

<section class="insights" aria-labelledby="{id}-title" data-testid="insights">
	<h2 id="{id}-title" tabindex="-1" bind:this={heading}>AI insights</h2>
	<p class="visually-hidden" role="status" data-testid="insights-announcement">{vm.announcement}</p>
	<ErrorPanel presenter={vm.errors} />
	{#if vm.message}<p class="message" role="alert">{vm.message}</p>{/if}

	{#if vm.status === 'ready' && vm.insights}
		{@render written(vm.insights)}
	{:else if vm.status === 'off'}
		<p>AI insights are turned off for your organization.</p>
	{:else if vm.status === 'none'}
		{#if vm.reason}<p data-testid="insights-reason">No insights were made. {reasonText(vm.reason)}</p>{/if}
		{#if vm.canAsk}
			<p class="hint" id="{id}-describe">
				Describe sends this file's content to your organization's AI provider, outside Rustdrive. What was sent cannot be called back.
			</p>
			<Button icon="insights" aria-describedby="{id}-describe" disabled={!vm.mayAsk || vm.errors.busy} onclick={() => void act(() => vm.describe())}>Describe</Button>
			{#if !vm.mayAsk}<p class="hint">You can ask again later.</p>{/if}
		{/if}
	{:else if !vm.errors.error}
		{#if vm.status === 'making'}
			<p class="progress"><Spinner label="Describing the file" showLabel /></p>
		{:else if vm.status === 'waiting'}
			<p>The AI provider does not answer right now. The file waits and is described once it does, which can take hours. You can leave this page.</p>
		{:else}
			<p class="progress"><Spinner label="Loading AI insights" showLabel /></p>
		{/if}
	{/if}
</section>

<style>
	h2:focus {
		outline: none;
	}
	h3 {
		margin: var(--space-3) 0 var(--space-1);
		font-size: var(--text-sm);
	}
	p {
		margin: var(--space-2) 0;
	}
	.origin {
		font-size: var(--text-sm);
		font-weight: 600;
	}
	.summary {
		overflow-wrap: anywhere;
	}
	.text {
		max-height: 16rem;
		overflow: auto;
		margin: 0 0 var(--space-2);
		padding: var(--space-3);
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		font-size: var(--text-sm);
		background: var(--color-bg);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
	}
	.suggestions {
		display: flex;
		flex-direction: column;
		gap: var(--space-2);
		margin: 0;
		padding: 0;
		list-style: none;
	}
	.suggestions li {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--space-3);
	}
	.name {
		overflow-wrap: anywhere;
	}
	.hint {
		font-size: var(--text-sm);
		color: var(--color-text-muted);
	}
	.message {
		color: var(--color-danger);
	}
</style>
