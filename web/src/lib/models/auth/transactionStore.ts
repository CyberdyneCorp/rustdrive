/**
 * The pending sign-in, kept across the redirect to Pyloros and back. It holds the PKCE verifier,
 * state and nonce, never a token, and is removed as soon as the callback reads it.
 */
export interface SignInTransaction {
	state: string;
	nonce: string;
	codeVerifier: string;
	returnTo: string;
}

export interface TransactionStore {
	save(transaction: SignInTransaction): void;
	/** Returns and removes the pending transaction. */
	take(): SignInTransaction | null;
}

const KEY = 'rustdrive.signin';

function isTransaction(value: unknown): value is SignInTransaction {
	if (typeof value !== 'object' || value === null) return false;
	const record = value as Record<string, unknown>;
	return ['state', 'nonce', 'codeVerifier', 'returnTo'].every((k) => typeof record[k] === 'string');
}

/** Survives the full-page redirect; sessionStorage is per tab and cleared when the tab closes. */
export function storageTransactionStore(storage: Storage): TransactionStore {
	return {
		save(transaction) {
			storage.setItem(KEY, JSON.stringify(transaction));
		},
		take() {
			const raw = storage.getItem(KEY);
			storage.removeItem(KEY);
			if (raw === null) return null;
			try {
				const parsed: unknown = JSON.parse(raw);
				return isTransaction(parsed) ? parsed : null;
			} catch {
				return null;
			}
		}
	};
}

export function memoryTransactionStore(): TransactionStore & { peek(): SignInTransaction | null } {
	let current: SignInTransaction | null = null;
	return {
		save(transaction) {
			current = transaction;
		},
		take() {
			const taken = current;
			current = null;
			return taken;
		},
		peek: () => current
	};
}
