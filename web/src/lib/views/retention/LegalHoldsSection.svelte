<script lang="ts">
	import type { HoldFilter } from '$lib/models/legalHolds/types';
	import type { LegalHoldsVM } from '$lib/viewmodels/retention/LegalHoldsVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate } from '../drive/driveFormat';
	import Badge from '../ui/Badge.svelte';
	import Button from '../ui/Button.svelte';
	import EmptyState from '../ui/EmptyState.svelte';
	import HoldFormDialog from './HoldFormDialog.svelte';
	import HoldTargetsDialog from './HoldTargetsDialog.svelte';
	import LiftHoldDialog from './LiftHoldDialog.svelte';
	import { holdNoticeText, targetsText, targetText } from './retentionText';

	/** The organization's legal holds: list, place, add targets, show targets, lift. */
	let { vm }: { vm: LegalHoldsVM } = $props();

	const filter = (value: string) => void vm.show(value as HoldFilter);
</script>

<section aria-labelledby="holds-title">
	<div class="heading">
		<h2 id="holds-title">Legal holds</h2>
		<label>
			Show
			<select value={vm.filter} onchange={(event) => filter(event.currentTarget.value)}>
				<option value="active">Active holds</option>
				<option value="all">Active and lifted holds</option>
			</select>
		</label>
		<Button variant="primary" icon="plus" onclick={() => vm.startHold()}>Place a hold</Button>
	</div>
	<p class="muted">
		While a hold is on a file, nobody can delete the file or any of its versions for good. Managing holds gives no
		access to the content, so targets are shown by ID.
	</p>
	<ErrorPanel presenter={vm.errors} />

	{#if vm.notice}
		{@const partly = vm.notice.partlyDeleted}
		<div class={['callout', partly.length > 0 && 'callout-warning']} role={partly.length > 0 ? 'alert' : 'status'} data-testid="hold-notice">
			<p>{holdNoticeText(vm.notice)}</p>
			{#if partly.length > 0}
				<p>
					<strong>Some content is already gone.</strong> A permanent delete had started on these targets before the hold.
					What is left of them is kept.
				</p>
				<ul>
					{#each partly as target (targetText(target))}<li>{targetText(target)}</li>{/each}
				</ul>
			{/if}
			<Button size="sm" onclick={() => vm.dismissNotice()}>Dismiss</Button>
		</div>
	{/if}

	{#if vm.loaded && vm.holds.length === 0}
		<div class="table-card">
			<EmptyState icon="lock" title={vm.filter === 'active' ? 'No active holds.' : 'No holds.'} />
		</div>
	{:else if vm.holds.length > 0}
		<div class="table-card">
			<table>
				<thead>
					<tr><th>Hold</th><th>Reason</th><th>Targets</th><th>Placed</th><th>Status</th><th><span class="visually-hidden">Actions</span></th></tr>
				</thead>
				<tbody>
					{#each vm.holds as hold (hold.id)}
						<tr data-testid="hold">
							<td class="name">{hold.name}</td>
							<td class="text">{hold.reason}</td>
							<td>{targetsText(hold)}</td>
							<td>{formatDate(hold.placedAt)}<br /><span class="muted">by {hold.placedBy}</span></td>
							<td class="text">
								{#if hold.release}
									<Badge>Lifted</Badge><br />
									<span class="muted">{formatDate(hold.release.at)} by {hold.release.by}: {hold.release.reason}</span>
								{:else}
									<Badge tone="accent">Active</Badge>
								{/if}
							</td>
							<td class="actions">
								<Button size="sm" aria-label={`Show the targets of ${hold.name}`} onclick={() => void vm.openTargets(hold)}>Targets</Button>
								{#if !hold.release}
									<Button size="sm" aria-label={`Add targets to ${hold.name}`} onclick={() => vm.startHold(hold)}>Add targets</Button>
									<Button size="sm" variant="danger" aria-label={`Lift ${hold.name}`} onclick={() => vm.startLift(hold)}>Lift</Button>
								{/if}
							</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
		{#if vm.nextPageToken}<Button onclick={() => void vm.loadMore()}>Load more</Button>{/if}
	{/if}
</section>

{#if vm.draft}
	<HoldFormDialog {vm} draft={vm.draft} />
{:else if vm.lifting}
	<LiftHoldDialog {vm} lifting={vm.lifting} />
{:else if vm.opened}
	<HoldTargetsDialog {vm} opened={vm.opened} />
{/if}

<style>
	section {
		margin-top: var(--space-7);
	}
	.heading {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--space-3);
	}
	.heading h2 {
		margin: 0;
		margin-right: auto;
	}
	.callout ul {
		flex-basis: 100%;
		margin: 0;
	}
	.name {
		font-weight: 550;
	}
	li,
	.name,
	.text {
		overflow-wrap: anywhere;
	}
</style>
