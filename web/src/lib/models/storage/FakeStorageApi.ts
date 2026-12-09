import { allows, fail, forbidden, notFound, type FileAccess } from '../fakeRules';
import type { StorageApi } from './StorageApi';
import type { ArchiveEstimate, ArchiveMode, ArweaveArchive, FileStorage, IpfsPin } from './types';

/**
 * In-memory storage with the server's rules: an unreadable file is 404; pinning and archiving
 * need write access (403) and their permission (403); an estimate issues a single-use token
 * bound to the file, the mode and the cost, and an archive with any other token is 409
 * `confirmation_invalid`; a balance below the cost is 402 `insufficient_credits` and archives
 * nothing. Prices are one winston per byte, plus nothing: the server's margin is its business.
 */
export class FakeStorageApi implements StorageApi {
	/** Files the caller can open, with the access it holds and their size in bytes. */
	readonly files = new Map<string, { access: FileAccess; size: number; versionId: string }>();
	readonly states = new Map<string, FileStorage>();
	/** Whether the caller holds `drive.storage.pin_ipfs` and `drive.storage.arweave_upload`. */
	canPin = true;
	canArchive = true;
	/** The tenant's credits, in winston. */
	balance = 1_000_000n;
	/** Every archive call that reached the server (sent a token), as `[fileId, mode]`. */
	readonly archiveCalls: [string, ArchiveMode][] = [];
	now = () => '2026-12-06T10:00:00Z';
	#tokens = new Map<string, { fileId: string; mode: ArchiveMode; cost: bigint }>();
	#next = 1;

	/** Adds a file the caller holds `access` on. */
	addFile(fileId: string, access: FileAccess = 'write', size = 100): void {
		const versionId = `v-${fileId}`;
		this.files.set(fileId, { access, size, versionId });
		this.states.set(fileId, {
			fileId,
			versionId,
			rustfs: { present: true, shredded: false },
			ipfs: [],
			arweave: []
		});
	}

	async storage(fileId: string): Promise<FileStorage> {
		this.#file(fileId, 'read');
		return structuredClone(this.#state(fileId));
	}

	async pin(fileId: string): Promise<IpfsPin> {
		this.#writable(fileId, this.canPin);
		const state = this.#state(fileId);
		const pin: IpfsPin = {
			versionId: state.versionId,
			state: 'pinning',
			shredded: false,
			requestedBy: 'ada',
			updatedAt: this.now()
		};
		state.ipfs.unshift(pin);
		return structuredClone(pin);
	}

	async unpin(fileId: string): Promise<IpfsPin> {
		this.#writable(fileId, this.canPin);
		const live =
			this.#state(fileId).ipfs.find((p) => p.state === 'pinning' || p.state === 'pinned') ?? notFound();
		live.state = 'unpinning';
		return structuredClone(live);
	}

	async estimate(fileId: string, mode: ArchiveMode): Promise<ArchiveEstimate> {
		const file = this.#writable(fileId, this.canArchive);
		const size = mode === 'full' ? file.size : 160;
		const cost = BigInt(size);
		const token = `token-${this.#next++}`;
		this.#tokens.set(token, { fileId, mode, cost });
		return {
			mode,
			size,
			cost: cost.toString(),
			balance: this.balance.toString(),
			permanent: true,
			notice: 'Arweave uploads are permanent and cannot be removed.',
			confirmationToken: token,
			expiresAt: '2026-12-06T10:10:00Z'
		};
	}

	async archive(fileId: string, mode: ArchiveMode, confirmationToken: string): Promise<ArweaveArchive> {
		this.#writable(fileId, this.canArchive);
		this.archiveCalls.push([fileId, mode]);
		const bound = this.#tokens.get(confirmationToken);
		if (!bound || bound.fileId !== fileId || bound.mode !== mode) {
			fail(409, 'confirmation_invalid', 'The confirmation token is invalid, used or expired.');
		}
		if (this.balance < bound.cost) fail(402, 'insufficient_credits', 'Not enough credits.');
		this.#tokens.delete(confirmationToken);
		this.balance -= bound.cost;
		const state = this.#state(fileId);
		const archive: ArweaveArchive = {
			id: `archive-${this.#next++}`,
			versionId: state.versionId,
			mode,
			state: 'pending',
			cost: bound.cost.toString(),
			confirmations: 0,
			shredded: false,
			requestedBy: 'ada',
			createdAt: this.now(),
			updatedAt: this.now()
		};
		state.arweave.unshift(archive);
		return structuredClone(archive);
	}

	#file(fileId: string, needed: FileAccess) {
		const file = this.files.get(fileId) ?? notFound();
		if (!allows(file.access, needed)) forbidden();
		return file;
	}

	#writable(fileId: string, permitted: boolean) {
		const file = this.#file(fileId, 'read');
		if (!permitted || !allows(file.access, 'write')) forbidden();
		return file;
	}

	#state(fileId: string): FileStorage {
		return this.states.get(fileId) ?? notFound();
	}
}
