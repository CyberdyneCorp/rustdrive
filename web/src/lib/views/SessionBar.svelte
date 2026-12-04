<script lang="ts">
	import type { User } from '$lib/models/auth/AuthService';

	interface Props {
		user: User;
		onSignOut: () => void;
	}

	let { user, onSignOut }: Props = $props();
</script>

<div class="session-bar">
	<!-- User-controlled text: always rendered as text, never as HTML. -->
	<span class="user-name" data-testid="user-name">{user.displayName}</span>
	<button type="button" onclick={onSignOut}>Sign out</button>
</div>

<style>
	.session-bar {
		display: flex;
		gap: 1rem;
		align-items: center;
	}
</style>
