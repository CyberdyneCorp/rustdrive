<script lang="ts">
	import type { LegalHoldsVM, OpenedHold } from '$lib/viewmodels/retention/LegalHoldsVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate } from '../drive/driveFormat';
	import Button from '../ui/Button.svelte';
	import Dialog from '../ui/Dialog.svelte';
	import { targetText } from './retentionText';

	/** What a hold is on: kinds and IDs as plain text, never a link to the content. */
	let { vm, opened }: { vm: LegalHoldsVM; opened: OpenedHold } = $props();
</script>

<Dialog
	title={`Targets of ${opened.hold.name}`}
	description="Shown by ID: managing holds gives no access to the content."
	onClose={() => vm.closeDialog()}
>
	<ErrorPanel presenter={vm.dialogErrors} />
	<ul>
		{#each opened.targets as held (targetText(held.target))}
			<li data-testid="held-target">
				{targetText(held.target)}<br />
				<span class="muted">
					{held.derived ? 'Added when it was moved out of a held place' : 'Added'}
					{formatDate(held.addedAt)}{held.addedBy ? ` by ${held.addedBy}` : ''}
				</span>
			</li>
		{/each}
	</ul>
	{#if opened.nextPageToken}<Button onclick={() => void vm.loadMoreTargets()}>Load more</Button>{/if}
</Dialog>

<style>
	ul {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	li {
		padding: var(--space-2) 0;
		border-bottom: 1px solid var(--color-border);
		overflow-wrap: anywhere;
	}
</style>
