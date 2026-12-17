<script lang="ts">
	import { TENANT_SCOPE } from '$lib/models/retention/types';
	import type { PolicyEditor, RetentionPoliciesVM } from '$lib/viewmodels/retention/RetentionPoliciesVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import Button from '../ui/Button.svelte';
	import Dialog from '../ui/Dialog.svelte';
	import PolicyPreview from './PolicyPreview.svelte';
	import { KEEP_DAYS, KEEP_LAST, TRASH_PERIOD } from './retentionText';
	import RuleField from './RuleField.svelte';

	/** The dialog that changes one scope's policy: the rules, then the server's preview to confirm. */
	let { vm, editor }: { vm: RetentionPoliciesVM; editor: PolicyEditor } = $props();

	const tenant = $derived(editor.policy.scope === TENANT_SCOPE);
	const inherit = $derived(tenant ? 'Installation default' : 'Inherit');

	function submit(event: SubmitEvent) {
		event.preventDefault();
		void vm.preview();
	}
</script>

<Dialog title={`Policy of ${vm.scopeName(editor.policy.scope)}`} onClose={() => vm.closeEditor()}>
	<ErrorPanel presenter={vm.editorErrors} />
	{#if editor.previewed}
		<PolicyPreview {vm} previewed={editor.previewed} />
	{:else}
		<form onsubmit={submit} aria-label="Policy rules">
			<RuleField bind:rule={editor.draft.trashDays} label={TRASH_PERIOD} unit="days" inheritLabel={inherit} forever />
			<RuleField bind:rule={editor.draft.versionKeepLast} label={KEEP_LAST} unit="versions" inheritLabel={tenant ? 'No rule' : inherit} />
			<RuleField bind:rule={editor.draft.versionKeepDays} label={KEEP_DAYS} unit="days" inheritLabel={tenant ? 'No rule' : inherit} />
			<p class="hint">
				The trash period is how long a deleted item can be restored. With both version rules set, a version is deleted
				only when both let it go. The current version and versions marked “Keep forever” are never deleted.
			</p>
			{#if editor.policy.pending}
				<p class="hint">A change of this policy is waiting. Confirming another one replaces it.</p>
			{/if}
			{#if editor.formError}<p class="form-error" role="alert">{editor.formError}</p>{/if}
			<div class="buttons">
				<Button type="submit" variant="primary" disabled={vm.editorErrors.busy}>Preview change</Button>
				<Button variant="ghost" onclick={() => vm.closeEditor()}>Close</Button>
			</div>
		</form>
	{/if}
</Dialog>

<style>
	form {
		display: flex;
		flex-direction: column;
		gap: var(--space-4);
	}
	.hint {
		margin: 0;
		font-size: var(--text-sm);
		color: var(--color-text-muted);
	}
	.form-error {
		margin: 0;
		color: var(--color-danger);
	}
	.buttons {
		display: flex;
		gap: var(--space-2);
	}
</style>
