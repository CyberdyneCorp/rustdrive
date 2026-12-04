<script lang="ts">
	import { page } from '$app/state';
	import { publicServices } from '$lib/di';
	import PublicTokenPage from '$lib/views/public/PublicTokenPage.svelte';

	const { publicApi } = publicServices();
	const token = $derived(page.params.token ?? '');
</script>

{#key token}
	<PublicTokenPage scope="s" {token} load={publicApi.shareLink}>
		<section data-testid="share-link">
			<h1>Shared with you</h1>
		</section>
	</PublicTokenPage>
{/key}
