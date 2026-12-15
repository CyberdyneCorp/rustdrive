<script lang="ts">
	import type { UserUsage } from '$lib/models/usage/types';
	import type { UsageAdminVM } from '$lib/viewmodels/usage/UsageAdminVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate, formatSize } from '../drive/driveFormat';
	import Button from '../ui/Button.svelte';
	import EmptyState from '../ui/EmptyState.svelte';
	import { PLAN_STATUS, sizeOrNone } from './adminText';
	import UsageChart from './UsageChart.svelte';

	/** Admin → Usage: the plan (read-only), a plan refresh, 30 days of usage, users and their caps. */
	let { vm }: { vm: UsageAdminVM } = $props();

	const when = (at: string | null | undefined) => (at ? formatDate(at) : 'Never');
	const editing = (user: UserUsage) => vm.draft?.subject === user.subject;
	const capped = (user: UserUsage) => user.capBytes !== null && user.capBytes !== undefined;

	function save(event: SubmitEvent) {
		event.preventDefault();
		void vm.saveCap();
	}
</script>

<header class="page-header">
	<div>
		<h1>Usage</h1>
		{#if vm.authorized}
			<p class="intro">Stored bytes count every version at its uploaded size, trash included. Caps limit one user within the organization's limit.</p>
		{/if}
	</div>
</header>
<ErrorPanel presenter={vm.errors} />

{#if vm.authorized === false}
	<section class="not-authorized callout callout-danger" role="status" aria-label="Not authorized">
		<h2>Not authorized</h2>
		<p>Reading usage and setting caps needs the <code>drive.admin.quotas</code> permission. Ask a tenant administrator for it.</p>
	</section>
{:else if vm.authorized && vm.overview}
	{@const overview = vm.overview}
	<section class="card plan" aria-label="Plan">
		<dl>
			<div><dt>Plan</dt><dd>{overview.tenant.plan ?? 'None'}</dd></div>
			<div><dt>Status</dt><dd>{PLAN_STATUS[overview.planStatus]}</dd></div>
			<div><dt>Last sync</dt><dd>{when(overview.syncedAt)}</dd></div>
			<div><dt>Limit</dt><dd>{sizeOrNone(overview.tenant.limitBytes, 'Unlimited')}</dd></div>
			<div><dt>Used</dt><dd>{formatSize(overview.tenant.usedBytes)}{overview.tenant.pendingBytes > 0 ? ` (+${formatSize(overview.tenant.pendingBytes)} uploading)` : ''}</dd></div>
			<div>
				<dt>Override</dt>
				<dd>{sizeOrNone(overview.overrideBytes, 'None')}{overview.overrideReason ? `: ${overview.overrideReason}` : ''}</dd>
			</div>
		</dl>
		{#if overview.syncError}
			<p class="sync-error">Last sync failed: {overview.syncError}</p>
		{/if}
		<div class="actions">
			<Button size="sm" icon="history" onclick={() => void vm.refreshPlan()}>Refresh plan</Button>
			{#if vm.refreshQueued}<span role="status">Plan sync queued; reload in a minute to see the result.</span>{/if}
		</div>
	</section>

	<h2>Last 30 days</h2>
	<div class="card"><UsageChart snapshots={vm.snapshots} max={vm.chartMax} /></div>

	<h2>Users</h2>
	{#if vm.users.length === 0}
		<div class="table-card"><EmptyState icon="users" title="Nobody has stored anything yet." /></div>
	{:else}
		<div class="table-card">
			<table>
				<thead>
					<tr><th>User</th><th>Used</th><th>Uploading</th><th>Cap</th><th><span class="visually-hidden">Actions</span></th></tr>
				</thead>
				<tbody>
					{#each vm.users as user (user.subject)}
						<tr data-testid="usage-user">
							<td>{user.subject}</td>
							<td>{formatSize(user.usedBytes)}</td>
							<td>{formatSize(user.pendingBytes)}</td>
							<td data-testid="usage-cap">
								{#if editing(user) && vm.draft}
									<form class="cap-form" onsubmit={save}>
										<label>
											<span class="visually-hidden">Cap of {user.subject} in GB</span>
											<input type="text" inputmode="decimal" bind:value={vm.draft.gigabytes} />
										</label>
										<span aria-hidden="true">GB</span>
										<Button size="sm" variant="primary" type="submit">Save</Button>
										<Button size="sm" variant="ghost" onclick={() => vm.cancelEdit()}>Cancel</Button>
										{#if vm.draft.error}<span class="field-error" role="alert">{vm.draft.error}</span>{/if}
									</form>
								{:else}
									{sizeOrNone(user.capBytes, 'No cap')}
								{/if}
							</td>
							<td class="row-actions">
								{#if !editing(user)}
									<Button size="sm" aria-label={`Set the cap of ${user.subject}`} onclick={() => vm.editCap(user)}>{capped(user) ? 'Change cap' : 'Set cap'}</Button>
									{#if capped(user)}
										<Button size="sm" variant="ghost" aria-label={`Clear the cap of ${user.subject}`} onclick={() => void vm.clearCap(user)}>Clear</Button>
									{/if}
								{/if}
							</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
		{#if vm.nextPageToken}
			<Button onclick={() => void vm.loadMore()}>Load more</Button>
		{/if}
	{/if}
{/if}

<style>
	h2 {
		margin: var(--space-7) 0 var(--space-3);
	}
	.not-authorized h2 {
		margin: 0;
		flex-basis: 100%;
	}
	dl {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(12rem, 1fr));
		gap: var(--space-3) var(--space-5);
		margin: 0;
	}
	dt {
		font-size: var(--text-xs);
		font-weight: 600;
		text-transform: uppercase;
		letter-spacing: 0.06em;
		color: var(--color-text-muted);
	}
	dd {
		margin: 0;
		font-weight: 550;
	}
	.sync-error {
		color: var(--color-danger);
	}
	.actions {
		display: flex;
		align-items: center;
		gap: var(--space-3);
		margin-top: var(--space-4);
		font-size: var(--text-sm);
	}
	.cap-form {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--space-2);
	}
	.cap-form input {
		width: 6rem;
	}
	.field-error {
		flex-basis: 100%;
		color: var(--color-danger);
		font-size: var(--text-sm);
	}
	.row-actions {
		text-align: right;
		white-space: nowrap;
	}
</style>
