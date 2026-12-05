<script lang="ts">
	import { tick } from 'svelte';
	import type { Composer } from '$lib/viewmodels/comments/Composer.svelte';

	interface Props {
		composer: Composer;
		label: string;
		submitLabel: string;
		busy: boolean;
		onsubmit: () => void;
		oncancel?: () => void;
	}

	/** A comment text box that suggests `@` mentions from the users who can read the file. */
	let { composer, label, submitLabel, busy, onsubmit, oncancel }: Props = $props();

	let input = $state<HTMLTextAreaElement | null>(null);

	function track(): void {
		if (input) composer.caret = input.selectionStart;
	}

	async function pick(user: string): Promise<void> {
		composer.pick(user);
		await tick();
		input?.focus();
		input?.setSelectionRange(composer.caret, composer.caret);
	}
</script>

<form
	class="composer"
	onsubmit={(event) => {
		event.preventDefault();
		onsubmit();
	}}
>
	<textarea
		bind:this={input}
		bind:value={composer.text}
		aria-label={label}
		rows="2"
		oninput={track}
		onkeyup={track}
		onclick={track}
	></textarea>
	{#if composer.suggestions.length > 0}
		<ul class="suggestions" aria-label="Mention someone who can read this file">
			{#each composer.suggestions as user (user)}
				<li><button type="button" onclick={() => void pick(user)}>@{user}</button></li>
			{/each}
		</ul>
	{/if}
	<button type="submit" disabled={busy || composer.empty}>{submitLabel}</button>
	{#if oncancel}<button type="button" onclick={oncancel}>Cancel</button>{/if}
</form>

<style>
	textarea {
		display: block;
		width: 100%;
	}
	.suggestions {
		list-style: none;
		margin: 0.25rem 0;
		padding: 0;
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem;
	}
</style>
