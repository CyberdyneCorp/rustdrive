<script lang="ts">
	import { page } from '$app/state';
	import { publicServices } from '$lib/di';
	import PublicTokenPage from '$lib/views/public/PublicTokenPage.svelte';

	const { publicApi } = publicServices();
	const token = $derived(page.params.token ?? '');
</script>

{#key token}
	<PublicTokenPage scope="r" {token} load={publicApi.fileRequest}>
		{#snippet children(request)}
			<section data-testid="file-request">
				<h1>{request.title}</h1>
			</section>
		{/snippet}
	</PublicTokenPage>
{/key}
