<script lang="ts">
	import { page } from '$app/state';
	import PublicLinkPage from '$lib/views/public/PublicLinkPage.svelte';

	const token = $derived(page.params.token ?? '');
</script>

{#key token}
	<PublicLinkPage {token} />
{/key}
