<script lang="ts">
	import type { AdminAi, AiProviderNotice } from '$lib/models/ai/types';
	import type { AiAdminVM } from '$lib/viewmodels/ai/AiAdminVM.svelte';
	import { formatDate } from '../drive/driveFormat';
	import ErrorPanel from '../ErrorPanel.svelte';
	import Badge from '../ui/Badge.svelte';
	import Button from '../ui/Button.svelte';
	import EmptyState from '../ui/EmptyState.svelte';
	import { CONSENT_STATE } from './consentText';
	import WithdrawDialog from './WithdrawDialog.svelte';

	/** Admin → AI: who would receive files, what is sent, the organization's consent, and its use. */
	let { vm }: { vm: AiAdminVM } = $props();
</script>

{#snippet provider(shown: AiProviderNotice)}
	<h2>Provider</h2>
	<section class="card" aria-label="Provider">
		<p>Described files go to <strong>{shown.id}</strong>, chosen by the operator of this installation. The operator says about it:</p>
		<blockquote data-testid="ai-notice" dir="auto">{shown.notice}</blockquote>
		{#if shown.encryptedTransport}
			<p>The connection to the provider is encrypted.</p>
		{:else}
			<div class="callout callout-warning" role="note" aria-label="Unencrypted connection">
				<p>
					<strong>The connection to the provider is not encrypted.</strong> Files travel to it in the clear: whoever can listen on the network
					between them can read them.
				</p>
			</div>
		{/if}
	</section>
{/snippet}

{#snippet sent()}
	<h2>What is sent</h2>
	<section class="card" aria-label="What is sent">
		<p>Only when a person with write access chooses <strong>Describe</strong> on a file:</p>
		<ul>
			<li>the content of that text file or picture; long texts are cut, and pictures are sent smaller and without position or other metadata</li>
			<li>the names of your organization's labels, to choose from</li>
		</ul>
		<p>
			Never sent: file names, folders, owners, comments, names of people or of your organization, and files in confidential folders, in the trash
			or in quarantine.
		</p>
		<p><strong>What was sent cannot be called back.</strong> Rustdrive can neither see nor delete what the provider keeps.</p>
	</section>
{/snippet}

{#snippet consent(overview: AdminAi)}
	{@const state = CONSENT_STATE[overview.state]}
	<h2>Consent</h2>
	<section class="card" aria-label="Consent">
		<p data-testid="ai-state"><Badge tone={state.tone}>{state.badge}</Badge></p>
		<p>{state.text}</p>
		{#if overview.consent}
			<p class="muted">
				Given by {overview.consent.givenBy} on {formatDate(overview.consent.givenAt)}.
				{#if overview.consent.withdrawnAt}Withdrawn by {overview.consent.withdrawnBy} on {formatDate(overview.consent.withdrawnAt)}.{/if}
			</p>
		{/if}
		<div class="actions">
			{#if vm.canConsent}
				<Button variant="primary" disabled={vm.errors.busy} onclick={() => void vm.consent()}>I have read the notice: allow AI processing</Button>
			{/if}
			{#if vm.canWithdraw}
				<Button variant="danger" disabled={vm.errors.busy} onclick={() => vm.askWithdraw()}>Withdraw consent</Button>
			{/if}
		</div>
	</section>
{/snippet}

{#snippet usage(overview: AdminAi)}
	<h2>Use in the last 30 days</h2>
	<p class="muted">At most {overview.dailyFiles} files a day (UTC) can be described.</p>
	<div class="table-card">
		{#if overview.usage.length === 0}
			<EmptyState icon="insights" title="No file has been described." />
		{:else}
			<table>
				<thead><tr><th>Day</th><th>Files</th><th>Tokens sent</th><th>Tokens received</th></tr></thead>
				<tbody>
					{#each overview.usage as day (day.day)}
						<tr data-testid="ai-usage-day"><td>{day.day}</td><td>{day.files}</td><td>{day.inputTokens}</td><td>{day.outputTokens}</td></tr>
					{/each}
				</tbody>
			</table>
		{/if}
	</div>
{/snippet}

<header class="page-header">
	<div>
		<h1>AI</h1>
		{#if vm.authorized}<p class="intro">Whether files of your organization may be described by an AI provider.</p>{/if}
	</div>
</header>
<ErrorPanel presenter={vm.errors} />
<p class="outcome" role="status" data-testid="ai-outcome">{vm.notice ?? ''}</p>

{#if vm.authorized === false}
	<section class="not-authorized callout callout-danger" role="status" aria-label="Not authorized">
		<h2>Not authorized</h2>
		<p>Allowing AI processing needs the <code>drive.admin.ai</code> permission. Ask a tenant administrator for it.</p>
	</section>
{:else if vm.off}
	<section class="card" aria-label="Turned off">
		<p>The operator of this installation has AI processing turned off. No file is sent and no insights are shown.</p>
		{#if vm.canWithdraw}
			<p>A consent your organization gave before counts again if the operator turns it on. You can withdraw it now.</p>
			<Button variant="danger" disabled={vm.errors.busy} onclick={() => vm.askWithdraw()}>Withdraw consent</Button>
		{/if}
	</section>
{:else if vm.overview?.provider}
	{#if vm.noticeChanged}
		<div class="callout callout-warning" role="alert">
			<p><strong>Nothing was allowed.</strong> The operator changed the provider or its notice after you opened this page. Read the current notice, then decide.</p>
		</div>
	{/if}
	{@render provider(vm.overview.provider)}
	{@render sent()}
	{@render consent(vm.overview)}
	{@render usage(vm.overview)}
{/if}
{#if vm.withdrawing}<WithdrawDialog {vm} />{/if}

<style>
	h2 {
		margin: var(--space-6) 0 var(--space-3);
	}
	.not-authorized h2 {
		margin: 0;
		flex-basis: 100%;
	}
	blockquote {
		margin: var(--space-3) 0;
		padding: var(--space-2) var(--space-4);
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		border-left: 3px solid var(--color-border-strong);
	}
	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: var(--space-2);
	}
	.outcome:empty {
		margin: 0;
	}
</style>
