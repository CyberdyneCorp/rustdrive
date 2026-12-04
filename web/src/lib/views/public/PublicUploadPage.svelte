<script lang="ts">
	import { untrack } from 'svelte';
	import { publicServices } from '$lib/di';
	import { anonymousUploads, signedInUploads } from '$lib/models/sharing/fileRequestUploads';
	import { PublicUploadVM, type UploadSession } from '$lib/viewmodels/public/PublicUploadVM.svelte';
	import PublicStatus from './PublicStatus.svelte';
	import PublicUploadView from './PublicUploadView.svelte';

	/**
	 * Wires the `/r/{token}` page. Uploads go with the token alone; only a request that requires
	 * sign-in loads the signed-in services, to upload with the user's token or to sign in first.
	 */
	let { token }: { token: string } = $props();

	const { publicApi, signedIn } = publicServices();

	async function session(): Promise<UploadSession> {
		const app = await signedIn();
		return {
			signedIn: app.auth.isSignedIn(),
			uploads: signedInUploads(app.api),
			startSignIn: () => app.auth.signIn(`/r/${encodeURIComponent(token)}`)
		};
	}

	const vm = new PublicUploadVM({ anonymous: anonymousUploads(publicApi), session });

	$effect(() => {
		const current = token;
		untrack(() => void vm.open(current));
	});
</script>

<PublicStatus scope="r" presenter={vm.errors} ready={vm.ready}>
	<PublicUploadView {vm} />
</PublicStatus>
