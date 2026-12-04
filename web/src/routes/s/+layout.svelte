<script lang="ts">
	import type { Snippet } from 'svelte';
	import PublicLayout from '$lib/views/public/PublicLayout.svelte';

	let { children }: { children: Snippet } = $props();
</script>

<PublicLayout scope="s">{@render children()}</PublicLayout>
