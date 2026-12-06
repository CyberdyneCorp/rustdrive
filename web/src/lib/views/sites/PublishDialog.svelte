<script lang="ts">
	/**
	 * The publish dialog of one folder (phase 6, decision C23): target, slug, options, the
	 * server's preview and the confirmation. Opened from the drive browser's toolbar. Placeholder
	 * (W1-CORE): W2-WEB-SITES writes it on PublishDialogVM.
	 */
	let { folderId, folderName, onClose }: { folderId: string; folderName: string; onClose: () => void } = $props();
</script>

<div class="publish" role="dialog" aria-label={`Publish ${folderName}`} data-folder-id={folderId}>
	<h2>Publish {folderName}</h2>
	<p>Not available yet.</p>
	<button type="button" onclick={onClose}>Close</button>
</div>
