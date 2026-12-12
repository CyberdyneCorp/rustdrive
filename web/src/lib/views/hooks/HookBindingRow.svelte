<script lang="ts">
	import type { HookBindingVM } from '$lib/viewmodels/hooks/HookBindingVM.svelte';
	import BindingForm from './BindingForm.svelte';
	import { bindingFilterText, TRIGGER_LABELS } from './hooksText';

	/** One binding: what it runs and on which uploads, enable or disable, edit, roll back, remove. */
	interface Props {
		row: HookBindingVM;
		/** "reject_executables v2". */
		label: string;
	}

	let { row, label }: Props = $props();
	let rebindTo = $state('');

	async function rebind() {
		if (rebindTo === '') return;
		await row.rebind(rebindTo);
		rebindTo = '';
	}
</script>

<li class="binding" data-testid="hook-binding" class:disabled={!row.binding.enabled}>
	<div class="summary">
		<strong>{label}</strong>
		<span>{TRIGGER_LABELS[row.binding.trigger]}</span>
		<span>Priority {row.binding.priority}</span>
		<span>{bindingFilterText(row.binding.filter, row.folderName)}</span>
		{#if row.binding.failOpen}<span>Fail open</span>{/if}
		<span class="state">{row.binding.enabled ? 'Enabled' : 'Disabled'}</span>
	</div>
	<div class="actions">
		{#if row.binding.enabled}
			<button type="button" aria-label={`Disable ${label}`} onclick={() => void row.setEnabled(false)}>Disable</button>
		{:else}
			<button type="button" aria-label={`Enable ${label}`} onclick={() => void row.setEnabled(true)}>Enable</button>
		{/if}
		<button type="button" aria-label={`Edit ${label}`} onclick={() => row.startEdit()}>Edit</button>
		{#if row.otherVersions.length > 0}
			<label>
				<span class="visually-hidden">Other version of {label}</span>
				<select bind:value={rebindTo}>
					<option value="" disabled>Other version…</option>
					{#each row.otherVersions as version (version.id)}
						<option value={version.id}>v{version.version}</option>
					{/each}
				</select>
			</label>
			<button type="button" disabled={rebindTo === ''} onclick={() => void rebind()}>Use this version</button>
		{/if}
		<button type="button" aria-label={`Remove ${label}`} onclick={() => row.askRemove()}>Remove</button>
	</div>
	{#if row.confirmingRemove}
		<div class="confirm" role="alertdialog" aria-label="Remove binding">
			<p>Remove this binding? The component stays stored.</p>
			<button type="button" onclick={() => void row.confirmRemove()}>Remove</button>
			<button type="button" onclick={() => row.cancelRemove()}>Cancel</button>
		</div>
	{/if}
	{#if row.form}
		<BindingForm form={row.form} submitLabel="Save" onSubmit={() => row.saveEdit()} onCancel={() => row.cancelEdit()} />
	{/if}
</li>

<style>
	.binding {
		border-bottom: 1px solid var(--color-border);
		padding: 0.5rem 0;
	}
	.binding.disabled .summary {
		color: var(--color-text-muted);
	}
	.summary,
	.actions,
	.confirm {
		display: flex;
		gap: 0.75rem;
		align-items: center;
		flex-wrap: wrap;
	}
	.actions {
		margin-top: 0.25rem;
		gap: 0.5rem;
	}
	.confirm p {
		margin: 0;
	}
	.state {
		font-weight: 600;
	}
	.visually-hidden {
		position: absolute;
		width: 1px;
		height: 1px;
		overflow: hidden;
		clip-path: inset(50%);
	}
</style>
