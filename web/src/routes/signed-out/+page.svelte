<script lang="ts">
	import { services } from '$lib/di';
	import SignedOutView from '$lib/views/SignedOutView.svelte';

	const { auth } = services();
</script>

<SignedOutView onSignIn={() => void auth.signIn('/')} />
