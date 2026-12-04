<script lang="ts">
	import { ROLES_FOR_SUBJECT } from '$lib/models/sharing/roles';
	import type { ShareRole } from '$lib/models/sharing/SharingApi';
	import type { ShareDialogVM } from '$lib/viewmodels/share/ShareDialogVM.svelte';
	import { ROLE_LABELS } from './shareText';

	/** Make another user the owner (personal drives; the server refuses anyone but the owner). */
	let { vm }: { vm: ShareDialogVM } = $props();

	let newOwner = $state('');
	let keep = $state<ShareRole>('editor');
	const keptRoles = ROLES_FOR_SUBJECT.user.filter((role) => role !== 'owner');

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		if (await vm.transferOwnership(newOwner, keep)) newOwner = '';
	}
</script>

<details>
	<summary>Transfer ownership</summary>
	<form onsubmit={submit} aria-label="Transfer ownership">
		<label>
			New owner's user ID
			<input bind:value={newOwner} required autocomplete="off" />
		</label>
		<label>
			Your role afterwards
			<select bind:value={keep}>
				{#each keptRoles as role (role)}
					<option value={role}>{ROLE_LABELS[role]}</option>
				{/each}
			</select>
		</label>
		<button type="submit" disabled={vm.errors.busy}>Transfer</button>
	</form>
</details>

<style>
	details {
		margin: 0.75rem 0;
	}
	form {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		align-items: flex-end;
		margin-top: 0.5rem;
	}
	label {
		display: flex;
		flex-direction: column;
		font-size: 0.875rem;
	}
</style>
