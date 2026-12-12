<script lang="ts">
	import type { HookBindingTrigger, HookComponent } from '$lib/models/hooks/types';
	import type { BindingFormVM } from '$lib/viewmodels/hooks/BindingFormVM.svelte';
	import { failOpenApplies } from '$lib/viewmodels/hooks/bindingDraft';
	import RootFolderPicker from '../accessKeys/RootFolderPicker.svelte';
	import { TRIGGER_LABELS } from './hooksText';

	/**
	 * The binding form. With `components` it creates a binding (component version, trigger and
	 * whether it starts enabled); without, it edits one (filter, priority, fail-open). Fail-open shows for pre-commit only.
	 */
	interface Props {
		form: BindingFormVM;
		components?: readonly HookComponent[];
		submitLabel: string;
		onSubmit: () => Promise<boolean>;
		onCancel: () => void;
	}

	let { form, components, submitLabel, onSubmit, onCancel }: Props = $props();
	const triggers: HookBindingTrigger[] = ['pre_commit', 'post_commit'];

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		await onSubmit();
	}
</script>

<form class="binding-form" onsubmit={submit} aria-label={components ? 'New binding' : 'Edit binding'}>
	{#if components}
		<label>
			Component version
			<select bind:value={form.draft.componentId}>
				<option value="" disabled>Choose a version</option>
				{#each components as component (component.id)}
					<option value={component.id}>{component.name} v{component.version}</option>
				{/each}
			</select>
		</label>
		<label>
			Trigger
			<select bind:value={form.draft.trigger}>
				{#each triggers as trigger (trigger)}
					<option value={trigger}>{TRIGGER_LABELS[trigger]}</option>
				{/each}
			</select>
		</label>
	{/if}
	<label>
		Priority (lower runs first)
		<input type="number" step="1" bind:value={form.draft.priority} />
	</label>
	<div class="folder">
		<span>Folder: <strong data-testid="binding-folder">{form.draft.folder?.name ?? 'Every folder'}</strong></span>
		<button type="button" onclick={() => void form.openPicker()}>Choose folder</button>
		{#if form.draft.folder}
			<button type="button" onclick={() => form.clearFolder()}>Every folder</button>
		{/if}
	</div>
	{#if form.picker}
		<RootFolderPicker picker={form.picker} onUse={() => form.usePickedFolder()} onCancel={() => form.closePicker()} />
	{/if}
	<label>
		MIME types
		<input type="text" autocomplete="off" placeholder="application/pdf (empty: all)" bind:value={form.draft.mimeTypes} />
	</label>
	<label>
		Smallest size (bytes)
		<input type="number" min="0" step="1" bind:value={form.draft.minSize} />
	</label>
	<label>
		Largest size (bytes)
		<input type="number" min="0" step="1" bind:value={form.draft.maxSize} />
	</label>
	{#if failOpenApplies(form.draft)}
		<label class="inline">
			<input type="checkbox" bind:checked={form.draft.failOpen} />
			Accept the upload when the hook fails (fail open)
		</label>
	{/if}
	{#if components}
		<label class="inline">
			<input type="checkbox" bind:checked={form.draft.enabled} />
			Enabled
		</label>
	{/if}
	{#if form.formError}
		<p class="form-error" role="alert">{form.formError}</p>
	{/if}
	<div class="buttons">
		<button type="submit">{submitLabel}</button>
		<button type="button" onclick={onCancel}>Cancel</button>
	</div>
</form>

<style>
	.binding-form {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
		padding: 0.5rem 0.75rem;
		margin: 0.5rem 0;
		max-width: 36rem;
	}
	label {
		display: flex;
		flex-direction: column;
	}
	label.inline {
		flex-direction: row;
		gap: 0.25rem;
		align-items: center;
	}
	.folder,
	.buttons {
		display: flex;
		gap: 0.5rem;
		align-items: center;
		flex-wrap: wrap;
	}
	.form-error {
		color: var(--color-danger);
		margin: 0;
	}
</style>
