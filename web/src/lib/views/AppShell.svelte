<script lang="ts">
	import { tick, type Snippet } from 'svelte';
	import { resolve } from '$app/paths';
	import { ADMIN_AI } from '$lib/models/ai/types';
	import { ADMIN_HOOKS } from '$lib/models/hooks/types';
	import { ADMIN_LEGAL_HOLD } from '$lib/models/legalHolds/types';
	import { ADMIN_RETENTION } from '$lib/models/retention/types';
	import { PUBLISH_SITE } from '$lib/models/sites/types';
	import { ADMIN_QUOTAS } from '$lib/models/usage/types';
	import type { ShellVM } from '$lib/viewmodels/ShellVM.svelte';
	import type { UsageVM } from '$lib/viewmodels/usage/UsageVM.svelte';
	import ErrorPanel from './ErrorPanel.svelte';
	import { navSection, type NavSection } from './navigation';
	import SessionBar from './SessionBar.svelte';
	import Icon from './ui/Icon.svelte';
	import IconButton from './ui/IconButton.svelte';
	import type { IconName } from './ui/icons';
	import { provideShellSlots } from './ui/shellSlots.svelte';
	import UsageBanner from './usage/UsageBanner.svelte';
	import UsageBar from './usage/UsageBar.svelte';

	interface Props {
		shell: ShellVM;
		/** The current path, for the sidebar's active entry. */
		path?: string;
		/** The open drive, if any: the sidebar then links its trash. */
		driveId?: string;
		/** The signed-in user's storage usage: the sidebar bar and the warning banner. */
		usage?: UsageVM | null;
		children: Snippet;
	}

	let { shell, path = '', driveId, usage = null, children }: Props = $props();

	const slots = provideShellSlots();
	const navId = $props.id();
	const toggleId = `${navId}-toggle`;
	let navOpen = $state(false);
	let sidebar = $state<HTMLElement | null>(null);
	const current = $derived(navSection(path));

	/** Opens the drawer below 768 px and moves focus to its first link; the page behind goes inert. */
	async function openNav() {
		navOpen = true;
		await tick();
		sidebar?.querySelector<HTMLElement>('nav a')?.focus();
	}

	/** Closes the drawer and gives focus back to the button that opened it, once that is no longer inert. */
	async function closeNav() {
		navOpen = false;
		await tick();
		document.getElementById(toggleId)?.focus();
	}

	// The drawer exists only on narrow screens: widening the window closes it, so nothing stays inert.
	$effect(() => {
		if (typeof window.matchMedia !== 'function') return;
		const wide = window.matchMedia('(min-width: 768px)');
		const onChange = () => wide.matches && (navOpen = false);
		wide.addEventListener('change', onChange);
		return () => wide.removeEventListener('change', onChange);
	});
</script>

{#snippet entry(href: string, section: NavSection, icon: IconName, label: string)}
	<li>
		<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- every caller passes a resolve() result -->
		<a {href} class="entry" aria-current={current === section ? 'page' : undefined} onclick={() => (navOpen = false)}>
			<Icon name={icon} />
			<span>{label}</span>
		</a>
	</li>
{/snippet}

{#snippet brand()}
	<a class="brand" href={resolve('/')}>
		<span class="logo" aria-hidden="true"><Icon name="drive" size={18} /></span>
		<span>Rustdrive</span>
	</a>
{/snippet}

<div class="app" class:signed-in={!!shell.user}>
	{#if shell.user}
		<!-- svelte-ignore a11y_no_static_element_interactions -->
		<div
			class="sidebar"
			class:open={navOpen}
			id={navId}
			bind:this={sidebar}
			onkeydown={(event) => navOpen && event.key === 'Escape' && void closeNav()}
		>
			{@render brand()}
			<nav aria-label="App">
				<ul>
					{@render entry(resolve('/'), 'drives', 'drive', 'My drives')}
					{@render entry(resolve('/shared-with-me'), 'shared', 'users', 'Shared with me')}
					{#if driveId}
						{@render entry(resolve('/drives/[driveId]/trash', { driveId }), 'trash', 'trash', 'Trash')}
					{/if}
				</ul>
			</nav>
			{#if slots.folders}
				<div class="folders">{@render slots.folders()}</div>
			{/if}
			<div class="footer">
				{#if usage}<UsageBar {usage} />{/if}
				<nav aria-label="Manage" class="manage">
					<p class="group" aria-hidden="true">Manage</p>
					<ul>
						{@render entry(resolve('/settings/access-keys'), 'settings', 'key', 'Settings')}
						{@render entry(resolve('/settings/webhooks'), 'webhooks', 'webhooks', 'Webhooks')}
						{#if shell.holds(ADMIN_HOOKS)}
							{@render entry(resolve('/admin/hooks'), 'hooks', 'hooks', 'Hooks')}
						{/if}
						{#if shell.holds(ADMIN_QUOTAS)}
							{@render entry(resolve('/admin/usage'), 'usage', 'storage', 'Usage')}
						{/if}
						{#if shell.holds(ADMIN_RETENTION) || shell.holds(ADMIN_LEGAL_HOLD)}
							{@render entry(resolve('/admin/retention'), 'retention', 'lock', 'Retention')}
						{/if}
						{#if shell.holds(ADMIN_AI)}
							{@render entry(resolve('/admin/ai'), 'ai', 'insights', 'AI')}
						{/if}
						{#if shell.holds(PUBLISH_SITE)}
							{@render entry(resolve('/sites'), 'sites', 'sites', 'Sites')}
						{/if}
					</ul>
				</nav>
			</div>
		</div>
		{#if navOpen}
			<!-- A pointer shortcut only: Escape and the links close the navigation for the keyboard. -->
			<div class="scrim" aria-hidden="true" onclick={() => void closeNav()}></div>
		{/if}
	{/if}

	<div class="column" inert={navOpen}>
		<header class="topbar">
			{#if shell.user}
				<IconButton
					class="nav-toggle"
					id={toggleId}
					label="Open navigation"
					icon="menu"
					aria-expanded={navOpen}
					aria-controls={navId}
					onclick={() => void (navOpen ? closeNav() : openNav())}
				/>
			{/if}
			<span class="topbar-brand">{@render brand()}</span>
			<div class="search-slot">
				{#if slots.search}{@render slots.search()}{/if}
			</div>
			{#if shell.user}
				<SessionBar user={shell.user} onSignOut={() => void shell.signOut()} />
			{/if}
		</header>

		<main>
			{#if usage && shell.user}<UsageBanner {usage} />{/if}
			<ErrorPanel
				presenter={shell.errors}
				onRetry={() => void shell.retry()}
				onSignIn={() => void shell.signInAgain()}
			/>
			{#if shell.ready}
				{@render children()}
			{/if}
		</main>
	</div>
</div>

<style>
	.app {
		min-height: 100dvh;
	}
	.app.signed-in {
		display: grid;
		grid-template-columns: var(--sidebar-width) minmax(0, 1fr);
	}
	.sidebar {
		position: sticky;
		top: 0;
		display: flex;
		flex-direction: column;
		gap: var(--space-4);
		height: 100dvh;
		padding: var(--space-4) var(--space-3);
		overflow: hidden;
		background: var(--color-surface);
		border-right: 1px solid var(--color-border);
	}
	.brand {
		display: inline-flex;
		align-items: center;
		gap: var(--space-2);
		padding: var(--space-1) var(--space-2);
		font-size: var(--text-lg);
		font-weight: 700;
		letter-spacing: -0.02em;
		color: var(--color-text);
	}
	.brand:hover {
		text-decoration: none;
	}
	.logo {
		display: grid;
		place-items: center;
		width: 2rem;
		height: 2rem;
		border-radius: var(--radius-md);
		color: var(--color-accent-contrast);
		background: var(--color-accent);
	}
	nav ul {
		display: flex;
		flex-direction: column;
		gap: 2px;
		margin: 0;
		padding: 0;
		list-style: none;
	}
	.entry {
		display: flex;
		align-items: center;
		gap: var(--space-3);
		padding: var(--space-2) var(--space-3);
		border-radius: var(--radius-md);
		font-weight: 550;
		color: var(--color-text-muted);
		transition:
			background-color var(--duration) ease,
			color var(--duration) ease;
	}
	.entry:hover {
		color: var(--color-text);
		background: var(--color-hover);
		text-decoration: none;
	}
	.entry[aria-current='page'] {
		color: var(--color-accent);
		background: var(--color-accent-soft);
	}
	.group {
		margin: 0 0 var(--space-1);
		padding: 0 var(--space-3);
		font-size: var(--text-xs);
		font-weight: 600;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		color: var(--color-text-muted);
	}
	.folders {
		flex: 0 1 auto;
		min-height: 4rem;
		overflow-y: auto;
		margin: 0 calc(-1 * var(--space-3));
		padding: 0 var(--space-3);
	}
	.footer {
		flex: none;
		margin-top: auto;
	}
	.manage {
		padding-top: var(--space-3);
		border-top: 1px solid var(--color-border);
	}
	.column {
		display: flex;
		flex-direction: column;
		min-width: 0;
	}
	.topbar {
		position: sticky;
		top: 0;
		z-index: 20;
		display: flex;
		align-items: center;
		gap: var(--space-4);
		min-height: 4rem;
		padding: var(--space-3) var(--space-6);
		background: color-mix(in srgb, var(--color-bg) 88%, transparent);
		backdrop-filter: blur(8px);
		border-bottom: 1px solid var(--color-border);
	}
	.signed-in .topbar-brand,
	.topbar :global(.nav-toggle) {
		display: none;
	}
	.search-slot {
		flex: 1;
		min-width: 0;
	}
	main {
		padding: var(--space-6);
		min-width: 0;
	}
	.scrim {
		display: none;
	}
	@media (max-width: 767px) {
		.app.signed-in {
			display: block;
		}
		.sidebar {
			position: fixed;
			inset: 0 auto 0 0;
			z-index: 40;
			width: min(18rem, 85vw);
			box-shadow: var(--shadow-md);
			transform: translateX(-100%);
			visibility: hidden;
			transition:
				transform var(--duration) ease,
				visibility var(--duration);
		}
		.sidebar.open {
			transform: none;
			visibility: visible;
			/* Visible at once on opening, so focus can move in; closing keeps it visible while it slides out. */
			transition: transform var(--duration) ease;
		}
		.scrim {
			display: block;
			position: fixed;
			inset: 0;
			z-index: 35;
			background: var(--color-overlay);
		}
		.signed-in .topbar-brand,
		.topbar :global(.nav-toggle) {
			display: inline-flex;
		}
		.topbar {
			flex-wrap: wrap;
			gap: var(--space-2);
			padding: var(--space-2) var(--space-3);
		}
		.search-slot {
			order: 3;
			flex-basis: 100%;
		}
		.search-slot:empty {
			display: none;
		}
		.topbar :global(.session-bar) {
			margin-left: auto;
		}
		main {
			padding: var(--space-4) var(--space-3);
		}
	}
</style>
