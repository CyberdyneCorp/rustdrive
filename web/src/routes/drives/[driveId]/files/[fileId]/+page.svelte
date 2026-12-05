<script lang="ts">
	import { page } from '$app/state';
	import PreviewPage from '$lib/views/preview/PreviewPage.svelte';
</script>

<PreviewPage driveId={page.params.driveId ?? ''} fileId={page.params.fileId ?? ''} />
