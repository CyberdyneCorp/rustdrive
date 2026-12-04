<script lang="ts">
	import { page } from '$app/state';
	import DriveBrowserPage from '$lib/views/drive/DriveBrowserPage.svelte';
</script>

<DriveBrowserPage driveId={page.params.driveId ?? ''} folderId={page.params.folderId} />
