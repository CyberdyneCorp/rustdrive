<script lang="ts">
	import { inheritsAll } from '$lib/models/retention/types';
	import type { PolicyEditor, RetentionPoliciesVM } from '$lib/viewmodels/retention/RetentionPoliciesVM.svelte';
	import { formatDate } from '../drive/driveFormat';
	import Button from '../ui/Button.svelte';
	import { dueText, rulesText } from './retentionText';

	/** What the change would do, as the server answered, and its confirmation. */
	let { vm, previewed }: { vm: RetentionPoliciesVM; previewed: NonNullable<PolicyEditor['previewed']> } = $props();

	const preview = $derived(previewed.preview);
</script>

<section aria-label="Preview of the change">
	<p>{rulesText(previewed.rules)}</p>
	{#if inheritsAll(previewed.rules)}<p>No rule is set here any more, so this removes the policy.</p>{/if}
	{#if preview.shortens}
		<div class="callout callout-warning">
			<p><strong>This change can delete content sooner.</strong> {dueText(preview.due)}</p>
			<p>It applies on {formatDate(preview.effectiveAt)}. Until then the current rules apply and you can cancel it.</p>
		</div>
	{:else}
		<p>This change deletes nothing sooner. It applies as soon as you confirm it.</p>
	{/if}
	{#if preview.current.pending}
		<p>It replaces the change that waits until {formatDate(preview.current.pending.effectiveAt)}.</p>
	{/if}
	<div class="buttons">
		<Button variant={preview.shortens ? 'danger' : 'primary'} disabled={vm.editorErrors.busy} onclick={() => void vm.confirm()}>
			Confirm change
		</Button>
		<Button disabled={vm.editorErrors.busy} onclick={() => vm.changeRules()}>Back to the rules</Button>
	</div>
</section>

<style>
	.buttons {
		display: flex;
		gap: var(--space-2);
	}
</style>
