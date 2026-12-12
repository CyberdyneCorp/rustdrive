<script lang="ts">
	import { tick } from 'svelte';
	import type { Suggestion } from '$lib/models/search/suggest';
	import type { SearchVM } from '$lib/viewmodels/search/SearchVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import Button from '../ui/Button.svelte';
	import Icon from '../ui/Icon.svelte';

	interface Props {
		vm: SearchVM;
	}

	let { vm }: Props = $props();

	let input = $state<HTMLInputElement | null>(null);
	const id = $props.id();
	const listId = `${id}-suggestions`;
	const errorId = `${id}-error`;
	const placeholder = 'Search, e.g. label:finance AND name ~ "q4"';
	const open = $derived((vm.suggestions?.items.length ?? 0) > 0);

	// A rejected query: put the caret on the character the API pointed at.
	$effect(() => {
		const mark = vm.queryError;
		if (!mark || !input) return;
		input.focus();
		input.setSelectionRange(mark.index, mark.index + mark.at.length);
	});

	async function placeCaret() {
		await tick();
		input?.focus();
		input?.setSelectionRange(vm.caret, vm.caret);
	}

	function choose(suggestion: Suggestion) {
		vm.choose(suggestion);
		void placeCaret();
	}

	function keydown(event: KeyboardEvent) {
		const wasOpen = open;
		if (!vm.key(event.key)) return;
		event.preventDefault();
		if (wasOpen && event.key === 'Enter') void placeCaret();
	}

	function submit(event: SubmitEvent) {
		event.preventDefault();
		void vm.submit();
	}
</script>

<div class="search-box">
	<form class="search" role="search" onsubmit={submit}>
		<div class="field">
			<span class="field-icon"><Icon name="search" /></span>
			<input
				bind:this={input}
				type="search"
				role="combobox"
				aria-label="Search files"
				aria-autocomplete="list"
				aria-expanded={open}
				aria-controls={listId}
				aria-activedescendant={vm.highlighted >= 0 ? `${listId}-${vm.highlighted}` : undefined}
				aria-invalid={vm.queryError !== null}
				aria-describedby={vm.queryError ? errorId : undefined}
				{placeholder}
				autocomplete="off"
				spellcheck="false"
				value={vm.query}
				onfocus={() => void vm.load()}
				oninput={(event) => vm.input(event.currentTarget.value, event.currentTarget.selectionStart ?? event.currentTarget.value.length)}
				onkeydown={keydown}
				onblur={() => vm.dismissSuggestions()}
			/>
			<ul id={listId} class="suggestions" role="listbox" aria-label="Suggestions" hidden={!open}>
				{#each vm.suggestions?.items ?? [] as suggestion, index (suggestion.label)}
					<!-- The keyboard stays in the combobox input (arrows and Enter), as the ARIA pattern has it. -->
					<!-- svelte-ignore a11y_click_events_have_key_events -->
					<li
						id={`${listId}-${index}`}
						role="option"
						aria-selected={index === vm.highlighted}
						onmousedown={(event) => event.preventDefault()}
						onclick={() => choose(suggestion)}
					>
						<code>{suggestion.label}</code> <span class="hint">{suggestion.hint}</span>
					</li>
				{/each}
			</ul>
		</div>
		<button type="submit" class="submit" disabled={vm.loading}>Search</button>
		{#if vm.active}
			<Button variant="ghost" icon="close" onclick={() => vm.clear()}>Back to folder</Button>
		{/if}
	</form>
	<div class="feedback">
		{#if vm.queryError}
			<div class="query-error" id={errorId} role="alert">
				<p>{vm.queryError.message}</p>
				<pre data-testid="query-error-mark">{vm.queryError.before}<mark>{vm.queryError.at || ' '}</mark>{vm.queryError.after}</pre>
			</div>
		{/if}
		<!-- Other failures of a search, shown whether or not results are up, with a retry when transient. -->
		<ErrorPanel presenter={vm.errors} />
	</div>
</div>

<style>
	.search-box {
		position: relative;
		max-width: 46rem;
	}
	.search {
		display: flex;
		gap: var(--space-2);
		align-items: center;
	}
	.field {
		position: relative;
		flex: 1;
		min-width: 0;
	}
	.field-icon {
		position: absolute;
		left: var(--space-3);
		top: 50%;
		display: inline-flex;
		color: var(--color-text-muted);
		transform: translateY(-50%);
		pointer-events: none;
	}
	.field input {
		width: 100%;
		min-height: 2.5rem;
		padding-left: 2.5rem;
		background: var(--color-surface);
		border-radius: var(--radius-full);
		box-shadow: var(--shadow-sm);
	}
	.field input::-webkit-search-cancel-button {
		cursor: pointer;
	}
	.submit {
		min-height: 2.5rem;
		border-radius: var(--radius-full);
		padding: 0 var(--space-4);
	}
	.suggestions {
		position: absolute;
		z-index: 25;
		top: calc(100% + var(--space-1));
		left: 0;
		right: 0;
		margin: 0;
		padding: var(--space-1);
		list-style: none;
		background: var(--color-surface-raised);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
		box-shadow: var(--shadow-md);
	}
	.suggestions li {
		display: flex;
		align-items: baseline;
		gap: var(--space-2);
		padding: var(--space-2) var(--space-3);
		border-radius: var(--radius-sm);
		cursor: pointer;
	}
	.suggestions li:hover {
		background: var(--color-hover);
	}
	.suggestions li[aria-selected='true'] {
		background: var(--color-selected);
	}
	.hint {
		color: var(--color-text-muted);
		font-size: var(--text-sm);
	}
	.feedback {
		position: absolute;
		z-index: 24;
		top: calc(100% + var(--space-2));
		left: 0;
		right: 0;
	}
	.feedback:empty {
		display: none;
	}
	.query-error {
		padding: var(--space-3) var(--space-4);
		color: var(--color-danger);
		background: var(--color-surface-raised);
		border: 1px solid var(--color-danger);
		border-radius: var(--radius-md);
		box-shadow: var(--shadow-md);
	}
	.query-error p {
		margin: 0;
	}
	.query-error pre {
		margin: var(--space-2) 0 0;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		color: var(--color-text);
	}
	.query-error mark {
		color: inherit;
		background: var(--color-danger-soft);
		text-decoration: underline wavy var(--color-danger);
	}
</style>
