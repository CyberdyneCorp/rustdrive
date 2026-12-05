<script lang="ts">
	import type { Snippet } from 'svelte';
	import { resolve } from '$app/paths';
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
		margin-left: auto;
		margin-right: 1rem;
	}
	main {
		padding: 1rem;
	}
</style>
