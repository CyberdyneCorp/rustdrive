<script lang="ts">
	import type { AiAdminVM } from '$lib/viewmodels/ai/AiAdminVM.svelte';
	import Button from '../ui/Button.svelte';
	import Dialog from '../ui/Dialog.svelte';

	/** Says what a withdrawal deletes, and asks for a confirmation. */
	let { vm }: { vm: AiAdminVM } = $props();
</script>

<Dialog title="Withdraw consent" onClose={() => vm.cancelWithdraw()}>
	<ul>
		<li>No more files are sent, and files that wait are not sent either.</li>
		<li>All AI insights of your organization are hidden at once and then deleted: summaries, texts and suggestions. Consenting again does not bring them back.</li>
		<li>Files, and labels that people accepted, stay.</li>
		<li>What the provider already received cannot be called back.</li>
	</ul>
	<div class="buttons">
		<Button variant="danger" onclick={() => void vm.withdraw()}>Withdraw and delete insights</Button>
		<Button variant="ghost" onclick={() => vm.cancelWithdraw()}>Cancel</Button>
	</div>
</Dialog>

<style>
	ul {
		margin: 0 0 var(--space-4);
		padding-left: var(--space-5);
	}
	.buttons {
		display: flex;
		gap: var(--space-2);
	}
</style>
