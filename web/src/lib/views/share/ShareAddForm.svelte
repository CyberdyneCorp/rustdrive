<script lang="ts">
	import { ROLES_FOR_SUBJECT } from '$lib/models/sharing/roles';
	import type { ShareRole, SubjectType } from '$lib/models/sharing/SharingApi';
	import type { ShareDialogVM } from '$lib/viewmodels/share/ShareDialogVM.svelte';
	import { ROLE_LABELS, SUBJECT_TYPE_LABELS } from './shareText';

	/** Grant a role to a user, group or the organization. */
	let { vm }: { vm: ShareDialogVM } = $props();

	let type = $state<SubjectType>('user');
	let id = $state('');
	let role = $state<ShareRole>('viewer');
	const roles = $derived(ROLES_FOR_SUBJECT[type]);

	function pickType(next: SubjectType) {
		type = next;
		// Keep the role only when the new kind of subject can hold it.
		if (!ROLES_FOR_SUBJECT[next].includes(role)) role = 'viewer';
	}

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		if (await vm.grant({ type, id }, role)) id = '';
	}
</script>

<form class="add" onsubmit={submit} aria-label="Share with">
	<label>
		Share with
		<select value={type} onchange={(event) => pickType(event.currentTarget.value as SubjectType)}>
			{#each Object.entries(SUBJECT_TYPE_LABELS) as [value, label] (value)}
				<option {value}>{label}</option>
			{/each}
		</select>
	</label>
	<label>
		{SUBJECT_TYPE_LABELS[type]} ID
		<input bind:value={id} required autocomplete="off" />
	</label>
	<label>
		Role
		<select bind:value={role}>
			{#each roles as value (value)}
				<option {value}>{ROLE_LABELS[value]}</option>
			{/each}
		</select>
	</label>
	<button type="submit" disabled={vm.errors.busy}>Share</button>
</form>

<style>
	.add {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		align-items: flex-end;
		margin: 0.75rem 0;
	}
	label {
		display: flex;
		flex-direction: column;
		font-size: 0.875rem;
	}
</style>
