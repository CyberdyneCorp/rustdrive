<script lang="ts">
	import type { LinkRole, ShareLink } from '$lib/models/sharing/LinksApi';
	import { EMPTY_LINK_DRAFT, type LinkDraft, type LinkManagerVM } from '$lib/viewmodels/links/LinkManagerVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import { formatDate } from '../drive/driveFormat';
	import CreatedUrl from '../share/CreatedUrl.svelte';
	import { LINK_ROLE_LABELS, optionalNumber } from '../share/shareText';

	/** Share links of a node: create (URL shown once), list with settings and usage, revoke. */
	let { vm }: { vm: LinkManagerVM } = $props();

	const headingId = $props.id();
	let draft = $state<LinkDraft>({ ...EMPTY_LINK_DRAFT });

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		const sent = { ...draft, expiresInDays: optionalNumber(draft.expiresInDays), maxDownloads: optionalNumber(draft.maxDownloads) };
		if (await vm.create(sent)) draft = { ...EMPTY_LINK_DRAFT };
	}

	function usage(link: ShareLink): string {
		return link.maxDownloads == null ? `${link.downloads} downloads` : `${link.downloads} of ${link.maxDownloads} downloads`;
	}
</script>

<section class="links" aria-labelledby={headingId}>
	<h3 id={headingId}>Links</h3>
	<ErrorPanel presenter={vm.errors} />

	{#if vm.createdUrl}
		<CreatedUrl label="New link" url={vm.createdUrl} copied={vm.copied} onCopy={() => void vm.copy()} onDone={() => vm.forgetCreated()} />
	{/if}

	<form onsubmit={submit} aria-label="Create a link">
		<label>
			Access
			<select bind:value={draft.role}>
				{#each Object.entries(LINK_ROLE_LABELS) as [value, label] (value)}
					<option value={value as LinkRole}>{label}</option>
				{/each}
			</select>
		</label>
		<label>
			Expires after (days)
			<input type="number" min="1" step="1" bind:value={draft.expiresInDays} />
		</label>
		<label>
			Password
			<input type="password" autocomplete="new-password" bind:value={draft.password} />
		</label>
		<label>
			Download limit
			<input type="number" min="1" step="1" bind:value={draft.maxDownloads} />
		</label>
		<button type="submit" disabled={vm.errors.busy}>Create link</button>
	</form>
	{#if vm.formError}
		<p class="form-error" role="alert">{vm.formError}</p>
	{/if}

	{#if vm.links.length > 0}
		<ul>
			{#each vm.links as link (link.id)}
				<li data-testid="link">
					<span>{LINK_ROLE_LABELS[link.role]}</span>
					<span>{link.expiresAt ? `expires ${formatDate(link.expiresAt)}` : 'no expiry'}</span>
					{#if link.hasPassword}<span>password</span>{/if}
					<span>{usage(link)}</span>
					{#if link.revokedAt}
						<span class="revoked">revoked</span>
					{:else}
						<button type="button" class="button-sm button-danger" onclick={() => void vm.revoke(link)}>Revoke</button>
					{/if}
				</li>
			{/each}
		</ul>
		{#if vm.nextPageToken}
			<button type="button" onclick={() => void vm.loadMore()}>Load more</button>
		{/if}
	{/if}
</section>

<style>
	h3 {
		font-size: 1rem;
	}
	form {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		align-items: flex-end;
	}
	label {
		display: flex;
		flex-direction: column;
		font-size: 0.875rem;
	}
	input[type='number'] {
		width: 7rem;
	}
	ul {
		list-style: none;
		padding: 0;
	}
	li {
		display: flex;
		flex-wrap: wrap;
		gap: 0.75rem;
		align-items: center;
		padding: var(--space-2) 0;
		font-size: var(--text-sm);
		border-bottom: 1px solid var(--color-border);
	}
	.revoked {
		color: var(--color-danger);
	}
	.form-error {
		color: var(--color-danger);
	}
</style>
