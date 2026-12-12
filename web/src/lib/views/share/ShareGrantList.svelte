<script lang="ts">
	import { ROLES_FOR_SUBJECT } from '$lib/models/sharing/roles';
	import type { Permission, ShareRole } from '$lib/models/sharing/SharingApi';
	import type { ShareDialogVM } from '$lib/viewmodels/share/ShareDialogVM.svelte';
	import { ROLE_LABELS, subjectLabel } from './shareText';

	/** The node's grants: direct ones (editable by a manager), then inherited ones with their source. */
	let { vm }: { vm: ShareDialogVM } = $props();

	/** A refused change (409) leaves the grant as it was, so the menu goes back to its role. */
	async function changeRole(grant: Permission, select: HTMLSelectElement) {
		await vm.changeRole(grant, select.value as ShareRole);
		select.value = vm.permissions.find((p) => p.id === grant.id)?.role ?? grant.role;
	}
</script>

<h3>People with access</h3>
{#if vm.permissions.length === 0}
	<p class="empty">Nobody else has access.</p>
{:else}
	<ul class="grants">
		{#each vm.direct as grant (grant.id)}
			{@const who = subjectLabel(grant.subject)}
			<li data-testid="grant">
				<span class="who">{who}</span>
				{#if vm.canManage}
					<label>
						<span class="visually-hidden">Role of {who}</span>
						<select
							value={grant.role}
							onchange={(event) => void changeRole(grant, event.currentTarget)}
						>
							{#each ROLES_FOR_SUBJECT[grant.subject.type] as role (role)}
								<option value={role}>{ROLE_LABELS[role]}</option>
							{/each}
						</select>
					</label>
					<button type="button" class="button-sm button-ghost" aria-label={`Remove ${who}`} onclick={() => void vm.revoke(grant)}>Remove</button>
				{:else}
					<span>{ROLE_LABELS[grant.role]}</span>
				{/if}
			</li>
		{/each}
		{#each vm.inherited as grant (grant.id)}
			<li data-testid="grant" class="inherited">
				<span class="who">{subjectLabel(grant.subject)}</span>
				<span>{ROLE_LABELS[grant.role]}</span>
				<span class="source">inherited from {vm.sourceName(grant)}</span>
			</li>
		{/each}
	</ul>
	{#if vm.nextPageToken}
		<button type="button" onclick={() => void vm.loadMore()}>Load more</button>
	{/if}
{/if}

<style>
	h3 {
		font-size: 1rem;
	}
	.grants {
		list-style: none;
		padding: 0;
		margin: 0;
	}
	.grants li {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		align-items: center;
		padding: var(--space-2) 0;
		border-bottom: 1px solid var(--color-border);
	}
	.who {
		flex: 1;
		overflow-wrap: anywhere;
	}
	.source,
	.empty {
		color: var(--color-text-muted);
		font-size: 0.875rem;
	}
	.visually-hidden {
		position: absolute;
		width: 1px;
		height: 1px;
		overflow: hidden;
		clip-path: inset(50%);
	}
</style>
