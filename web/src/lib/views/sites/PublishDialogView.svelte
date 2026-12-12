<script lang="ts">
	import type { SiteTarget } from '$lib/models/sites/types';
	import type { PublishDialogVM } from '$lib/viewmodels/sites/PublishDialogVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import Dialog from '../ui/Dialog.svelte';
	import PublishPreview from './PublishPreview.svelte';
	import PublishResult from './PublishResult.svelte';
	import { TARGETS, targetHint, targetLabel } from './sitesText';

	/** The publish dialog of one folder: the form, the server's preview and its confirmation, then the result. */
	let { vm, folderName, onClose }: { vm: PublishDialogVM; folderName: string; onClose: () => void } = $props();

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		await vm.loadPreview();
	}

	function pick(target: SiteTarget) {
		vm.setTarget(target);
	}
</script>

<Dialog title={`Publish ${folderName}`} {onClose}>
	<ErrorPanel presenter={vm.errors} />
	{#if vm.published}
		<PublishResult site={vm.published} {onClose} />
	{:else}
		<form onsubmit={submit} aria-label="Site settings">
			<fieldset>
				<legend>Where</legend>
				{#each TARGETS as target (target)}
					<label>
						<input
							type="radio"
							name="target"
							value={target}
							checked={vm.target === target}
							disabled={vm.targetLocked || vm.loading}
							onchange={() => pick(target)}
						/>
						{targetLabel(target)}
					</label>
				{/each}
				<p class="hint">{targetHint(vm.target)}</p>
				{#if vm.targetLocked}
					<p class="hint">This folder is already published; publishing again keeps its target and takes a new snapshot.</p>
				{/if}
			</fieldset>
			<label>
				Slug
				<input type="text" autocomplete="off" spellcheck="false" maxlength="63" placeholder="team-handbook" disabled={vm.loading} bind:value={vm.slug} />
			</label>
			{#if vm.offersCustomDomain}
				<label>
					Custom domain (optional)
					<input type="text" autocomplete="off" spellcheck="false" placeholder="docs.example.com" disabled={vm.loading} bind:value={vm.customDomain} />
				</label>
			{/if}
			<label class="check">
				<input type="checkbox" disabled={vm.loading} bind:checked={vm.spaFallback} />
				Serve index.html for unknown paths (single-page app)
			</label>
			{#if vm.formError}
				<p class="form-error" role="alert">{vm.formError}</p>
			{/if}
			<button type="submit" disabled={vm.errors.busy || vm.loading}>Preview</button>
		</form>
		{#if vm.preview}
			<PublishPreview {vm} preview={vm.preview} />
		{/if}
	{/if}
</Dialog>

<style>
	form {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		margin-top: 0.75rem;
	}
	fieldset {
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem 1rem;
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
	}
	label {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}
	fieldset label,
	label.check {
		flex-direction: row;
		align-items: center;
	}
	.hint {
		flex-basis: 100%;
		margin: 0;
		color: var(--color-text-muted);
	}
	.form-error {
		color: var(--color-danger);
		margin: 0;
	}
</style>
