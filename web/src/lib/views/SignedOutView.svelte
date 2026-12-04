<script lang="ts">
	let { onSignIn }: { onSignIn: () => void } = $props();
</script>

<p>You are signed out.</p>
<button type="button" onclick={onSignIn}>Sign in</button>
