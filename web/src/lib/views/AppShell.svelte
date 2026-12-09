<script lang="ts">
	import type { Snippet } from 'svelte';
	import { resolve } from '$app/paths';
	import { ADMIN_HOOKS } from '$lib/models/hooks/types';
	import { PUBLISH_SITE } from '$lib/models/sites/types';
	import type { ShellVM } from '$lib/viewmodels/ShellVM.svelte';
	import ErrorPanel from './ErrorPanel.svelte';
	import SessionBar from './SessionBar.svelte';

	interface Props {
		shell: ShellVM;
		children: Snippet;
	}

	let { shell, children }: Props = $props();
</script>

<header class="app-header">
	<span class="brand">Rustdrive</span>
	{#if shell.user}
		<nav aria-label="App">
			<a href={resolve('/settings/access-keys')}>Settings</a>
			<a href={resolve('/settings/webhooks')}>Webhooks</a>
			{#if shell.holds(ADMIN_HOOKS)}
				<a href={resolve('/admin/hooks')}>Hooks</a>
			{/if}
			{#if shell.holds(PUBLISH_SITE)}
				<a href={resolve('/sites')}>Sites</a>
			{/if}
		</nav>
		<SessionBar user={shell.user} onSignOut={() => void shell.signOut()} />
	{/if}
</header>

<main>
	<ErrorPanel
		presenter={shell.errors}
		onRetry={() => void shell.retry()}
		onSignIn={() => void shell.signInAgain()}
	/>
	{#if shell.ready}
		{@render children()}
	{/if}
</main>

<style>
	.app-header {
		display: flex;
		justify-content: space-between;
		align-items: center;
		padding: 0.75rem 1rem;
		border-bottom: 1px solid #ddd;
	}
	.brand {
		font-weight: 700;
	}
	nav {
		display: flex;
		gap: 1rem;
		margin-left: auto;
		margin-right: 1rem;
	}
	main {
		padding: 1rem;
	}
</style>
