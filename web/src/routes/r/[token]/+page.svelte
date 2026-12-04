<script lang="ts">
	import { page } from '$app/state';
	import PublicUploadPage from '$lib/views/public/PublicUploadPage.svelte';

	const token = $derived(page.params.token ?? '');
</script>

{#key token}
	<PublicUploadPage {token} />
{/key}
