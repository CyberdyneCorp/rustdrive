<script lang="ts">
	import type { RetentionAdminVM } from '$lib/viewmodels/retention/RetentionAdminVM.svelte';
	import ErrorPanel from '../ErrorPanel.svelte';
	import LegalHoldsSection from './LegalHoldsSection.svelte';
	import PoliciesSection from './PoliciesSection.svelte';

	/** Admin → Retention: the policies and the legal holds, each only for those who may manage them. */
	let { vm }: { vm: RetentionAdminVM } = $props();
</script>

<header class="page-header">
	<div>
		<h1>Retention</h1>
		{#if vm.authorized}<p class="intro">What your organization keeps, and for how long.</p>{/if}
	</div>
</header>
<ErrorPanel presenter={vm.errors} />

{#if vm.authorized === false}
	<section class="not-authorized callout callout-danger" role="status" aria-label="Not authorized">
		<h2>Not authorized</h2>
		<p>
			Policies need the <code>drive.admin.retention</code> permission and legal holds the
			<code>drive.admin.legal_hold</code> permission. Ask a tenant administrator for them.
		</p>
	</section>
{/if}
{#if vm.policies}<PoliciesSection vm={vm.policies} />{/if}
{#if vm.legalHolds}<LegalHoldsSection vm={vm.legalHolds} />{/if}

<style>
	.not-authorized h2 {
		margin: 0;
		flex-basis: 100%;
	}
</style>
