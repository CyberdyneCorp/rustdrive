/**
 * The pending sign-in, kept across the redirect to Pyloros and back. It holds the PKCE verifier,
 * state and nonce, never a token, and is removed as soon as the callback reads it.
 */
export interface SignInTransaction {
	state: string;
	nonce: string;
	codeVerifier: string;
	returnTo: string;
	/** Whether the request asked for `rustdrive:admin`; absent means no. */
	admin?: boolean;
}

/**
 * What is left of a sign-in whose callback was read: its state and where it was going, never the
 * verifier or nonce, so it can start a new sign-in but never finish the spent one.
 */
export interface SpentSignIn {
	state: string;
	returnTo: string;
	admin?: boolean;
}

export interface TransactionStore {
	/** Saves a new pending sign-in and forgets any spent one. */
	save(transaction: SignInTransaction): void;
	/** Returns and removes the pending transaction. */
	take(): SignInTransaction | null;
	/** Records the sign-in whose callback is being completed, until `takeSpent` removes it. */
	markSpent(spent: SpentSignIn): void;
	/** Returns and removes the spent sign-in. */
	takeSpent(): SpentSignIn | null;
}

const KEY = 'rustdrive.signin';
const SPENT_KEY = 'rustdrive.signin.spent';

function hasFields(value: unknown, strings: readonly string[]): boolean {
	if (typeof value !== 'object' || value === null) return false;
	const record = value as Record<string, unknown>;
	const ok = strings.every((k) => typeof record[k] === 'string');
	return ok && (record.admin === undefined || typeof record.admin === 'boolean');
}

function isTransaction(value: unknown): value is SignInTransaction {
	return hasFields(value, ['state', 'nonce', 'codeVerifier', 'returnTo']);
}

function isSpent(value: unknown): value is SpentSignIn {
	return hasFields(value, ['state', 'returnTo']);
}

/** Reads and removes `key`, keeping it only when it parses as the expected shape. */
function takeItem<T>(storage: Storage, key: string, accept: (value: unknown) => value is T): T | null {
	const raw = storage.getItem(key);
	storage.removeItem(key);
	if (raw === null) return null;
	try {
		const parsed: unknown = JSON.parse(raw);
		return accept(parsed) ? parsed : null;
	} catch {
		return null;
	}
}

/** Survives the full-page redirect; sessionStorage is per tab and cleared when the tab closes. */
export function storageTransactionStore(storage: Storage): TransactionStore {
	return {
		save(transaction) {
			storage.removeItem(SPENT_KEY);
			storage.setItem(KEY, JSON.stringify(transaction));
		},
		take: () => takeItem(storage, KEY, isTransaction),
		markSpent(spent) {
			storage.setItem(SPENT_KEY, JSON.stringify(spent));
		},
		takeSpent: () => takeItem(storage, SPENT_KEY, isSpent)
	};
}

export function memoryTransactionStore(): TransactionStore & { peek(): SignInTransaction | null } {
	let current: SignInTransaction | null = null;
	let spent: SpentSignIn | null = null;
	return {
		save(transaction) {
			spent = null;
			current = transaction;
		},
		markSpent(value) {
			spent = value;
		},
		takeSpent() {
			const taken = spent;
			spent = null;
			return taken;
		},
		take() {
			const taken = current;
			current = null;
			return taken;
		},
		peek: () => current
	};
}
