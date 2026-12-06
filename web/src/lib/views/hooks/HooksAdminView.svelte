<script lang="ts">
	import type { HooksAdminVM } from '$lib/viewmodels/hooks/HooksAdminVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate, formatSize } from '../drive/driveFormat';
	import BindingForm from './BindingForm.svelte';
	import HookBindingRow from './HookBindingRow.svelte';
	import HookTestPanel from './HookTestPanel.svelte';
	import HookUploadForm from './HookUploadForm.svelte';

	/** Admin → Upload hooks: components (upload, test, runs) and bindings. */
	let { vm }: { vm: HooksAdminVM } = $props();
</script>

<h1>Upload hooks</h1>
<ErrorPanel presenter={vm.errors} />

{#if vm.authorized === false}
	<section class="not-authorized" role="status" aria-label="Not authorized">
		<h2>Not authorized</h2>
		<p>Managing upload hooks needs the <code>drive.admin.hooks</code> permission. Ask a tenant administrator for it.</p>
	</section>
{:else if vm.authorized}
	<p class="intro">Upload a WebAssembly component, test it on a sample file, then bind it to run before or after uploads commit.</p>
	<HookUploadForm {vm} />

	<h2>Components</h2>
	{#if vm.loaded && vm.components.length === 0}
		<p class="empty">No components uploaded yet.</p>
	{:else if vm.components.length > 0}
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
						<td>{component.state === 'bound' ? 'Bound' : 'Staged'}</td>
						<td>{formatSize(component.size)}</td>
						<td><code title={component.sha256}>{component.sha256.slice(0, 12)}…</code></td>
						<td>{formatDate(component.createdAt)} by {component.createdBy}</td>
						<td>
							<button type="button" aria-label={`Test and runs of ${component.name} v${component.version}`} onclick={() => void vm.select(component)}>Test and runs</button>
						</td>
					</tr>
				{/each}
			</tbody>
		</table>
	{/if}

	{#if vm.selected}
		{#key vm.selected.id}
			<HookTestPanel {vm} component={vm.selected} />
		{/key}
	{/if}

	<h2>Bindings</h2>
	{#if vm.components.length > 0 && !vm.newBinding}
		<button type="button" onclick={() => vm.openNewBinding()}>New binding</button>
	{/if}
	{#if vm.newBinding}
		<BindingForm form={vm.newBinding} components={vm.components} submitLabel="Create binding" onSubmit={() => vm.createBinding()} onCancel={() => vm.closeNewBinding()} />
	{/if}
	{#if vm.loaded && vm.bindings.length === 0}
		<p class="empty">No bindings: no hook runs on uploads.</p>
	{:else if vm.bindings.length > 0}
		<ul class="bindings">
			{#each vm.bindings as row (row.binding.id)}
				<HookBindingRow {row} label={vm.componentLabel(row.binding.componentId)} />
			{/each}
		</ul>
	{/if}
{/if}

<style>
	.intro,
	.empty {
		color: #555;
	}
	.not-authorized {
		border: 1px solid #c62828;
		border-radius: 4px;
		padding: 0.5rem 1rem;
	}
	table {
		width: 100%;
		border-collapse: collapse;
		margin: 0.5rem 0;
	}
	th,
	td {
		text-align: left;
		padding: 0.25rem 0.5rem;
		border-bottom: 1px solid #eee;
		overflow-wrap: anywhere;
	}
	tr.selected td {
		background: #e8f0fe;
	}
	.bindings {
		list-style: none;
		padding: 0;
	}
	.visually-hidden {
		position: absolute;
		width: 1px;
		height: 1px;
		overflow: hidden;
		clip-path: inset(50%);
	}
</style>
