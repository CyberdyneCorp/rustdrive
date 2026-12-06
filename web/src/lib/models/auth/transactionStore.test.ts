import { describe, expect, it } from 'vitest';
import { MemoryStorage } from '$lib/testing/memoryStorage';
import { storageTransactionStore } from './transactionStore';

const TX = { state: 's', nonce: 'n', codeVerifier: 'v', returnTo: '/files' };

describe('storageTransactionStore', () => {
	it('returns the saved transaction once and removes it', () => {
		const storage = new MemoryStorage();
		const store = storageTransactionStore(storage);
		store.save(TX);

		expect(store.take()).toEqual(TX);
		expect(storage.length).toBe(0);
		expect(store.take()).toBeNull();
	});

	it('keeps the admin flag and refuses a non-boolean one', () => {
		const storage = new MemoryStorage();
		const store = storageTransactionStore(storage);
		store.save({ ...TX, admin: true });
		expect(store.take()).toEqual({ ...TX, admin: true });

		storage.setItem('rustdrive.signin', JSON.stringify({ ...TX, admin: 'yes' }));
		expect(store.take()).toBeNull();
	});

	it('drops a malformed entry', () => {
		const storage = new MemoryStorage();
		const store = storageTransactionStore(storage);
		storage.setItem('rustdrive.signin', '{not json');
		expect(store.take()).toBeNull();

		storage.setItem('rustdrive.signin', JSON.stringify({ state: 's' }));
		expect(store.take()).toBeNull();
		expect(storage.length).toBe(0);
	});
});
