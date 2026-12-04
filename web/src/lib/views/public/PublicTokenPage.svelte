<script lang="ts" generics="T">
	import type { Snippet } from 'svelte';
	import type { PublicScope } from '$lib/api/public';
	import { ErrorPresenterVM } from '$lib/viewmodels/ErrorPresenterVM.svelte';
	import PublicStatus from './PublicStatus.svelte';

	/**
	 * The frame of a page addressed by a public token: loads what the token points to once and shows
	 * the loading state, the not-found / gone / rate-limited failures (with a retry after 429), or
	 * `children` with the result. Routes key it by token, so another token gets a fresh instance.
	 */
	interface Props {
		scope: PublicScope;
		token: string;
		load: (token: string) => Promise<T>;
		children: Snippet<[T]>;
	}

	let { scope, token, load, children }: Props = $props();

	const errors = new ErrorPresenterVM();
	let loaded = $state<{ value: T } | null>(null);

	void errors.run(async () => {
		loaded = { value: await load(token) };
	});
</script>

<PublicStatus {scope} presenter={errors} ready={loaded !== null}>
	{#if loaded}{@render children(loaded.value)}{/if}
</PublicStatus>
