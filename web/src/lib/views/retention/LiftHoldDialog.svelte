<script lang="ts">
	import type { LiftDraft } from '$lib/viewmodels/retention/holdDraft';
	import type { LegalHoldsVM } from '$lib/viewmodels/retention/LegalHoldsVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import Button from '../ui/Button.svelte';
	import Dialog from '../ui/Dialog.svelte';

	/** Lifts a hold: a reason, and the hold's name typed as it is. */
	let { vm, lifting }: { vm: LegalHoldsVM; lifting: LiftDraft } = $props();

	function submit(event: SubmitEvent) {
		event.preventDefault();
		void vm.lift();
	}
</script>

<Dialog title={`Lift ${lifting.hold.name}`} onClose={() => vm.closeDialog()}>
	<ErrorPanel presenter={vm.dialogErrors} />
	<form onsubmit={submit} aria-label="Lift the hold">
		<p>
			A lifted hold cannot be made active again. Its content can then be deleted for good, unless another hold is on it.
			Automatic deletion waits 7 more days.
		</p>
		<label>
			Reason
			<textarea rows="2" bind:value={lifting.reason}></textarea>
		</label>
		<label>
			<span>Type the hold's name to confirm: <strong>{lifting.hold.name}</strong></span>
			<input type="text" autocomplete="off" spellcheck="false" bind:value={lifting.confirmName} />
		</label>
		{#if lifting.formError}<p class="form-error" role="alert">{lifting.formError}</p>{/if}
		<div class="buttons">
			<Button type="submit" variant="danger" disabled={!vm.canLift}>Lift hold</Button>
			<Button variant="ghost" onclick={() => vm.closeDialog()}>Cancel</Button>
		</div>
	</form>
</Dialog>

<style>
	form {
		display: flex;
		flex-direction: column;
		gap: var(--space-3);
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
