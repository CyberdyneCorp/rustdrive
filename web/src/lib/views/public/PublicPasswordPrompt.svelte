<script lang="ts">
	/** Asks for a link's password before anything of the link is shown. */
	interface Props {
		/** The last password was wrong. */
		rejected: boolean;
		busy: boolean;
		onSubmit: (password: string) => void;
	}

	let { rejected, busy, onSubmit }: Props = $props();

	let password = $state('');
	const errorId = $props.id();

	function focusOnMount(node: HTMLInputElement) {
		node.focus();
	}

	function submit(event: SubmitEvent) {
		event.preventDefault();
		onSubmit(password);
	}
</script>

<form class="password" onsubmit={submit} aria-label="Link password">
	<p>This link is protected by a password.</p>
	<label>
		Password
		<input
			type="password"
			autocomplete="current-password"
			required
			bind:value={password}
			aria-invalid={rejected}
			aria-describedby={rejected ? errorId : undefined}
			use:focusOnMount
		/>
	</label>
	{#if rejected}
		<p id={errorId} class="rejected" role="alert">That password is not right. Try again.</p>
	{/if}
	<button type="submit" disabled={busy || password === ''}>Open</button>
</form>

<style>
	.password {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		max-width: 22rem;
	}
	label {
		display: flex;
		flex-direction: column;
	}
	.rejected {
		color: #c62828;
		margin: 0;
	}
</style>
