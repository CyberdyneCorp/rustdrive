<script lang="ts">
	import type { FieldDescriptor } from '$lib/viewmodels/metadata/schemaFields';
	import type { SchemaFormVM } from '$lib/viewmodels/metadata/SchemaFormVM.svelte';
	import SchemaField from './SchemaField.svelte';

	/** One field of a generated metadata form; an object field renders its members inside. */
	interface Props {
		form: SchemaFormVM;
		field: FieldDescriptor;
		disabled: boolean;
	}

	let { form, field, disabled }: Props = $props();

	/** Unique per field instance: pointers such as `/a-b` and `/a/b` must not share an id. */
	const id = $props.id();
	const error = $derived(form.errorFor(field.pointer));
	const describedBy = $derived(
		[field.description ? `${id}-hint` : '', error ? `${id}-error` : ''].filter(Boolean).join(' ') || undefined
	);
	const value = $derived(form.inputs[field.pointer] ?? '');
	const onInput = (event: Event) => form.set(field.pointer, (event.currentTarget as HTMLInputElement).value);
</script>

{#if field.kind === 'object'}
	<fieldset class="object">
		<legend>{field.label}{field.required ? ' *' : ''}</legend>
		{#each field.children as child (child.pointer)}
			<SchemaField {form} field={child} {disabled} />
		{/each}
		{#if error}<p class="field-error">{error}</p>{/if}
	</fieldset>
{:else}
	<div class="field" data-testid="metadata-field">
		<label for={id}>{field.label}{field.required ? ' *' : ''}</label>
		{#if field.kind === 'enum'}
			<select {id} {value} {disabled} onchange={onInput} aria-required={field.required} aria-invalid={error ? 'true' : undefined} aria-describedby={describedBy}>
				<option value="">{field.required ? 'Choose…' : 'Not set'}</option>
				{#each field.options as option (option.key)}
					<option value={option.key}>{option.label}</option>
				{/each}
			</select>
		{:else if field.kind === 'boolean'}
			<select {id} {value} {disabled} onchange={onInput} aria-required={field.required} aria-invalid={error ? 'true' : undefined} aria-describedby={describedBy}>
				<option value="">Not set</option>
				<option value="true">Yes</option>
				<option value="false">No</option>
			</select>
		{:else if field.kind === 'list' || field.kind === 'json'}
			<textarea {id} {value} {disabled} oninput={onInput} rows="3" aria-required={field.required} aria-invalid={error ? 'true' : undefined} aria-describedby={describedBy}></textarea>
			{#if field.kind === 'list'}<p class="hint">One per line.</p>{/if}
		{:else}
			<input
				{id}
				{value}
				{disabled}
				oninput={onInput}
				type={field.kind === 'date' ? 'date' : 'text'}
				inputmode={field.kind === 'number' || field.kind === 'integer' ? 'decimal' : undefined}
				aria-required={field.required}
				aria-invalid={error ? 'true' : undefined}
				aria-describedby={describedBy}
			/>
		{/if}
		{#if field.description}<p class="hint" id="{id}-hint">{field.description}</p>{/if}
		{#if error}<p class="field-error" id="{id}-error">{error}</p>{/if}
	</div>
{/if}

<style>
	.field {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		margin-bottom: 0.75rem;
	}
	.object {
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
		margin: 0 0 0.75rem;
		padding: 0.5rem 0.75rem;
	}
	.hint {
		color: var(--color-text-muted);
		font-size: 0.8rem;
		margin: 0;
	}
	.field-error {
		color: var(--color-danger);
		font-size: 0.85rem;
		margin: 0;
	}
	textarea {
		font-family: monospace;
	}
</style>
