<script lang="ts">
	import type { HooksAdminVM } from '$lib/viewmodels/hooks/HooksAdminVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate, formatSize } from '../drive/driveFormat';
	import BindingForm from './BindingForm.svelte';
	import HookBindingRow from './HookBindingRow.svelte';
	import HookTestPanel from './HookTestPanel.svelte';
	import HookUploadForm from './HookUploadForm.svelte';
	import Badge from '../ui/Badge.svelte';
	import Button from '../ui/Button.svelte';
	import EmptyState from '../ui/EmptyState.svelte';
	/** Admin → Upload hooks: components (upload, test, runs) and bindings. */
	let { vm }: { vm: HooksAdminVM } = $props();
</script>

<header class="page-header">
	<div>
		<h1>Upload hooks</h1>
		{#if vm.authorized}
			<p class="intro">Upload a WebAssembly component, test it on a sample file, then bind it to run before or after uploads commit.</p>
		{/if}
	</div>
</header>
<ErrorPanel presenter={vm.errors} />

{#if vm.authorized === false}
	<section class="not-authorized callout callout-danger" role="status" aria-label="Not authorized">
		<h2>Not authorized</h2>
		<p>Managing upload hooks needs the <code>drive.admin.hooks</code> permission. Ask a tenant administrator for it.</p>
	</section>
{:else if vm.authorized}
	<div class="card"><HookUploadForm {vm} /></div>

	<h2>Components</h2>
	{#if vm.loaded && vm.components.length === 0}
		<div class="table-card"><EmptyState icon="hooks" title="No components uploaded yet." /></div>
	{:else if vm.components.length > 0}
		<div class="table-card">
		<table>
			<thead>
				<tr>
					<th>Name</th>
					<th>Version</th>
					<th>State</th>
					<th>Size</th>
					<th>SHA-256</th>
					<th>Uploaded</th>
					<th><span class="visually-hidden">Actions</span></th>
				</tr>
			</thead>
			<tbody>
				{#each vm.components as component (component.id)}
					<tr data-testid="hook-component" class:selected={vm.selected?.id === component.id}>
						<td>{component.name}</td>
						<td>{component.version}</td>
						<td><Badge tone={component.state === 'bound' ? 'success' : 'neutral'}>{component.state === 'bound' ? 'Bound' : 'Staged'}</Badge></td>
						<td>{formatSize(component.size)}</td>
						<td><code title={component.sha256}>{component.sha256.slice(0, 12)}…</code></td>
						<td>{formatDate(component.createdAt)} by {component.createdBy}</td>
						<td>
							<button type="button" class="button-sm" aria-label={`Test and runs of ${component.name} v${component.version}`} onclick={() => void vm.select(component)}>Test and runs</button>
						</td>
					</tr>
				{/each}
			</tbody>
		</table>
		</div>
	{/if}

	{#if vm.selected}
		{#key vm.selected.id}
			<HookTestPanel {vm} component={vm.selected} />
		{/key}
	{/if}

	<h2>Bindings</h2>
	{#if vm.components.length > 0 && !vm.newBinding}
		<Button variant="primary" icon="plus" onclick={() => vm.openNewBinding()}>New binding</Button>
	{/if}
	{#if vm.newBinding}
		<BindingForm form={vm.newBinding} components={vm.components} submitLabel="Create binding" onSubmit={() => vm.createBinding()} onCancel={() => vm.closeNewBinding()} />
	{/if}
	{#if vm.loaded && vm.bindings.length === 0}
		<div class="table-card"><EmptyState icon="hooks" title="No bindings: no hook runs on uploads." /></div>
	{:else if vm.bindings.length > 0}
		<ul class="bindings">
			{#each vm.bindings as row (row.binding.id)}
				<HookBindingRow {row} label={vm.componentLabel(row.binding.componentId)} />
			{/each}
		</ul>
	{/if}
{/if}

<style>
	h2 {
		margin: var(--space-7) 0 var(--space-3);
	}
	.not-authorized h2 {
		margin: 0;
		flex-basis: 100%;
	}
	tr.selected td {
		background: var(--color-accent-soft);
	}
	.bindings {
		list-style: none;
		padding: 0;
	}
</style>
