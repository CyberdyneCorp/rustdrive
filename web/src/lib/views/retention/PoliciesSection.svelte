<script lang="ts">
	import { allRules } from '$lib/models/retention/types';
	import type { RetentionPoliciesVM } from '$lib/viewmodels/retention/RetentionPoliciesVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import RootFolderPicker from '../accessKeys/RootFolderPicker.svelte';
	import { formatDate } from '../drive/driveFormat';
	import Button from '../ui/Button.svelte';
	import PolicyEditor from './PolicyEditor.svelte';
	import { KEEP_DAYS, KEEP_LAST, POLICY_NOTICES, rulesText, TRASH_PERIOD, trashText } from './retentionText';

	/** The policies by scope, with the values that apply, where each comes from, and waiting changes. */
	let { vm }: { vm: RetentionPoliciesVM } = $props();

	function openTyped(event: SubmitEvent) {
		event.preventDefault();
		void vm.editTypedFolder();
	}
</script>

{#snippet value(scope: string, text: string | undefined, source: string | undefined)}
	<td>
		{#if text !== undefined && source !== undefined}
			{text}<br /><span class="source">{vm.sourceText(scope, source)}</span>
		{:else}
			No rule
		{/if}
	</td>
{/snippet}

<section aria-labelledby="policies-title">
	<h2 id="policies-title">Policies</h2>
	<p class="muted">
		For each rule, the nearest folder that sets it wins, then the organization, then the installation. Without a
		version rule, no version is deleted automatically.
	</p>
	<ErrorPanel presenter={vm.errors} />
	{#if vm.notice}<p class="callout" role="status">{POLICY_NOTICES[vm.notice]}</p>{/if}

	{#if vm.loaded}
		<div class="table-card">
			<table>
				<thead>
					<tr>
						<th>Applies to</th><th>{TRASH_PERIOD}</th><th>{KEEP_LAST}</th><th>{KEEP_DAYS}</th>
						<th><span class="visually-hidden">Actions</span></th>
					</tr>
				</thead>
				<tbody>
					{#each vm.policies as policy (policy.scope)}
						{@const { scope, effective, pending } = policy}
						{@const name = vm.scopeName(scope)}
						<tr data-testid="policy">
							<!-- User-controlled names: rendered as text only. -->
							<td class="name">{name}</td>
							{@render value(scope, trashText(effective.trashDays.value), effective.trashDays.source)}
							{@render value(scope, effective.versionKeepLast?.value.toString(), effective.versionKeepLast?.source)}
							{@render value(scope, effective.versionKeepDays?.value.toString(), effective.versionKeepDays?.source)}
							<td class="actions">
								<Button size="sm" aria-label={`Change the policy of ${name}`} onclick={() => vm.edit(policy)}>Change</Button>
							</td>
						</tr>
						{#if pending}
							<tr class="pending" data-testid="policy-pending">
								<td colspan="4">
									<strong>Waiting until {formatDate(pending.effectiveAt)}:</strong>
									{rulesText(allRules(pending.rules))}
								</td>
								<td class="actions">
									<Button
										size="sm"
										aria-label={`Cancel the waiting change of ${name}`}
										disabled={vm.errors.busy}
										onclick={() => void vm.cancelPending(policy)}>Cancel change</Button
									>
								</td>
							</tr>
						{/if}
					{/each}
				</tbody>
			</table>
		</div>

		<form class="folder" onsubmit={openTyped} aria-label="Set a policy on a folder">
			<label>
				Folder ID
				<input type="text" autocomplete="off" spellcheck="false" aria-describedby="folder-hint" bind:value={vm.folderId} />
			</label>
			<Button type="submit" disabled={vm.errors.busy}>Set a policy</Button>
			<Button onclick={() => void vm.openPicker()}>Choose folder</Button>
			<p id="folder-hint" class="hint">The ID is the last part of the address when the folder is open.</p>
			{#if vm.folderError}<p class="form-error" role="alert">{vm.folderError}</p>{/if}
		</form>
		{#if vm.picker}
			<RootFolderPicker picker={vm.picker} onUse={() => void vm.usePickedFolder()} onCancel={() => vm.closePicker()} />
		{/if}
	{/if}
</section>

{#if vm.editor}<PolicyEditor {vm} editor={vm.editor} />{/if}

<style>
	.source,
	.hint {
		font-size: var(--text-sm);
		color: var(--color-text-muted);
	}
	.name {
		font-weight: 550;
		overflow-wrap: anywhere;
	}
	.pending {
		background: var(--color-warning-soft);
	}
	.folder {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-end;
		gap: var(--space-2) var(--space-3);
		margin-top: var(--space-4);
	}
	.folder label {
		flex: 0 1 24rem;
	}
	.hint,
	.form-error {
		flex-basis: 100%;
		margin: 0;
	}
	.form-error {
		color: var(--color-danger);
	}
</style>
