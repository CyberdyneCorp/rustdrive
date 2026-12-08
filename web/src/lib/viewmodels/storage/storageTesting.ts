import type { ChangeBatch, ChangeListener, ChangeSource } from '$lib/models/changes/ChangeFeed';
import type { Change } from '$lib/models/changes/ChangesApi';
import { FakeStorageApi } from '$lib/models/storage/FakeStorageApi';
import { ARWEAVE_UPLOAD, PIN_IPFS } from '$lib/models/storage/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { StorageStatusVM } from './StorageStatusVM.svelte';

/** A change source the test pushes batches through by hand. */
export class FakeChangeSource implements ChangeSource {
	readonly #listeners = new Set<ChangeListener>();

	get subscribers(): number {
		return this.#listeners.size;
	}

	subscribe(listener: ChangeListener): () => void {
		this.#listeners.add(listener);
		return () => this.#listeners.delete(listener);
	}

	emit(batch: ChangeBatch): void {
		for (const listener of this.#listeners) listener(batch);
	}

	/** One change of `kind` on `fileId`. */
	change(kind: string, fileId: string): void {
		const change: Change = { kind, fileId, at: '2026-12-06T10:00:00Z', fields: {} };
		this.emit({ changes: [change], resync: false });
	}
}

export const CID = 'bafkreibm6jg3ux5qumhcn2b3flc3tyu6dmlb4xa7u5bf44yegnrjhc4yeq';

/** A storage panel on file `f` with a caller holding `permissions` (both phase-6 ones by default). */
export function storageSetup(permissions: readonly string[] = [PIN_IPFS, ARWEAVE_UPLOAD]) {
	const api = new FakeStorageApi();
	api.addFile('f', 'write', 500);
	const copied: string[] = [];
	const vm = new StorageStatusVM({
		storage: api,
		permissions: async () => permissions,
		clipboard: { writeText: async (text) => void copied.push(text) },
		timers: new FakeTimers()
	});
	const feed = new FakeChangeSource();
	return { api, vm, feed, copied };
}

/** Marks the file's newest pin pinned with `CID`, as the pin job does. */
export function completePin(api: FakeStorageApi, fileId = 'f'): void {
	const pin = api.states.get(fileId)!.ipfs[0]!;
	pin.state = 'pinned';
	pin.cid = CID;
}

/** Gives file `f` a live pin of its current version, as a holder of the permission did. */
export async function pinFile(api: FakeStorageApi): Promise<void> {
	await api.pin('f');
	completePin(api);
}
