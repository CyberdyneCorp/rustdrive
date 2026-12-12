<script lang="ts">
	import type { User } from '$lib/models/auth/AuthService';
	import { initials } from './navigation';
	import Button from './ui/Button.svelte';

	interface Props {
		user: User;
		onSignOut: () => void;
	}

	let { user, onSignOut }: Props = $props();
</script>

<div class="session-bar">
	<span class="avatar" aria-hidden="true">{initials(user.displayName)}</span>
	<!-- User-controlled text: always rendered as text, never as HTML. -->
	<span class="user-name" data-testid="user-name">{user.displayName}</span>
	<Button variant="ghost" size="sm" icon="logout" onclick={onSignOut}>Sign out</Button>
</div>

<style>
	.session-bar {
		display: flex;
		gap: var(--space-2);
		align-items: center;
		min-width: 0;
	}
	.avatar {
		display: grid;
		place-items: center;
		flex: none;
		width: 2rem;
		height: 2rem;
		border-radius: 50%;
		font-size: var(--text-xs);
		font-weight: 700;
		color: var(--color-accent-contrast);
		background: var(--color-accent);
	}
	.user-name {
		max-width: 14rem;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-weight: 550;
	}
	@media (max-width: 600px) {
		.user-name {
			display: none;
		}
	}
</style>
