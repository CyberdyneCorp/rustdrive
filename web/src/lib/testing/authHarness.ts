import { PylorosAuthService } from '$lib/models/auth/PylorosAuthService';
import { storageTransactionStore } from '$lib/models/auth/transactionStore';
import { FakePyloros, type FakeUser } from './fakePyloros';
import { MemoryStorage } from './memoryStorage';

export const TEST_ISSUER = 'https://pyloros.example.com';
export const TEST_CLIENT_ID = 'cyb_web_client';
export const TEST_REDIRECT_URI = 'https://drive.example.com/auth/callback';
export const TEST_SIGNED_OUT_URI = 'https://drive.example.com/signed-out';

export interface AuthHarnessOptions {
	issuer?: string;
	user?: FakeUser;
	accessTokenTtlSeconds?: number;
}

/** A PylorosAuthService wired to a FakePyloros, with a controllable clock and fake storage. */
export function createAuthHarness(options: AuthHarnessOptions = {}) {
	const issuer = options.issuer ?? TEST_ISSUER;
	const pyloros = new FakePyloros({
		issuer,
		clientId: TEST_CLIENT_ID,
		redirectUris: [TEST_REDIRECT_URI],
		user: options.user ?? { sub: 'user-1', name: 'Ada Lovelace', email: 'ada@example.com' },
		accessTokenTtlSeconds: options.accessTokenTtlSeconds ?? 300
	});
	const storage = new MemoryStorage();
	const navigations: string[] = [];
	let now = 1_700_000_000_000;
	/** A fresh page in the same tab: nothing in memory, the same sessionStorage. */
	const loadPage = () =>
		new PylorosAuthService({
			issuer,
			clientId: TEST_CLIENT_ID,
			redirectUri: TEST_REDIRECT_URI,
			postLogoutRedirectUri: TEST_SIGNED_OUT_URI,
			navigate: (url) => navigations.push(url),
			transactions: storageTransactionStore(storage),
			fetch: pyloros.fetch,
			now: () => now
		});
	const auth = loadPage();

	const lastNavigation = (): string => {
		const url = navigations.at(-1);
		if (!url) throw new Error('no navigation happened');
		return url;
	};

	/** Starts sign-in and follows the redirect to Pyloros; returns the callback URL. */
	const startSignIn = async (returnTo = '/', options: { admin?: boolean } = {}): Promise<URL> => {
		await auth.signIn(returnTo, options);
		return pyloros.authorize(lastNavigation());
	};

	/** Runs the whole flow; returns where the app goes back to. */
	const signIn = async (returnTo = '/', options: { admin?: boolean } = {}): Promise<string> => {
		const back = await auth.completeSignIn(await startSignIn(returnTo, options));
		if (back === null) throw new Error('the sign-in restarted instead of completing');
		return back;
	};

	return {
		auth,
		pyloros,
		storage,
		navigations,
		lastNavigation,
		startSignIn,
		signIn,
		loadPage,
		advance: (ms: number) => {
			now += ms;
		}
	};
}
