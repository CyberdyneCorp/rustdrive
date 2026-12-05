<script lang="ts">
	import { tick } from 'svelte';
	import type { Suggestion } from '$lib/models/search/suggest';
	import type { SearchVM } from '$lib/viewmodels/search/SearchVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';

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

<form class="search" role="search" onsubmit={submit}>
	<div class="field">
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
	<button type="submit" disabled={vm.loading}>Search</button>
	{#if vm.active}
		<button type="button" onclick={() => vm.clear()}>Back to folder</button>
	{/if}
</form>
{#if vm.queryError}
	<div class="query-error" id={errorId} role="alert">
		<p>{vm.queryError.message}</p>
		<pre data-testid="query-error-mark">{vm.queryError.before}<mark>{vm.queryError.at || ' '}</mark>{vm.queryError.after}</pre>
	</div>
{/if}
<!-- Other failures of a search, shown whether or not results are up, with a retry when transient. -->
<ErrorPanel presenter={vm.errors} />

<style>
	.search {
		display: flex;
		gap: 0.5rem;
		align-items: flex-start;
		margin-bottom: 0.5rem;
	}
	.field {
		position: relative;
		flex: 1;
		max-width: 40rem;
	}
	.field input {
		width: 100%;
		box-sizing: border-box;
	}
	.field input[aria-invalid='true'] {
		border-color: #c62828;
	}
	.suggestions {
		position: absolute;
		z-index: 1;
		left: 0;
		right: 0;
		margin: 0;
		padding: 0;
		list-style: none;
		background: #fff;
		border: 1px solid #ccc;
	}
	.suggestions li {
		padding: 0.25rem 0.5rem;
		cursor: pointer;
	}
	.suggestions li[aria-selected='true'] {
		background: #e8f0fe;
	}
	.hint {
		color: #666;
		font-size: 0.85rem;
	}
	.query-error {
		color: #c62828;
		margin-bottom: 0.5rem;
	}
	.query-error p {
		margin: 0;
	}
	.query-error pre {
		margin: 0.25rem 0 0;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		color: inherit;
	}
	.query-error mark {
		background: #ffcdd2;
		text-decoration: underline wavy #c62828;
	}
</style>
