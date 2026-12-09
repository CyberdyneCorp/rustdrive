<script lang="ts">
	/**
	 * The storage panel of one file (phase 6, decision C23): its IPFS pins and Arweave archives,
	 * pin and archive actions. Mounted next to the file's metadata on the preview page and in the
	 * drive browser's side area. Placeholder (W1-CORE): W2-WEB-STORAGE writes it on
	 * StorageStatusVM and ArchiveDialogVM.
	 */
	let { fileId, onClose }: { fileId: string; onClose?: () => void } = $props();
</script>

<section class="storage" aria-label="Storage" data-file-id={fileId}>
	<h2>Storage</h2>
	<p>Not available yet.</p>
	{#if onClose}
		<button type="button" onclick={onClose}>Close</button>
	{/if}
</section>
