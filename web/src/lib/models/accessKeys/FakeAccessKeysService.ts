import { forbidden, invalid, notFound } from '../fakeRules';
import type { AccessKeysService } from './AccessKeysService';
import { isAccessKeyLabel, isGuestOnly, type AccessKey, type Caller, type CreatedAccessKey, type NewAccessKey } from './types';

const KINDS = new Set(['s3', 'webdav']);

/**
 * In-memory credentials with the server's rules (decision C16): a guest-only caller cannot create
 * (403), an invalid label or kind is 400, a root the caller cannot read is 404 and a readable root
 * that is not a folder is 400, revoking an unknown credential is 404. Lists newest first and never
 * returns a secret after creation.
 */
export class FakeAccessKeysService implements AccessKeysService {
	/** The caller's credentials, oldest first. */
	readonly keys: AccessKey[] = [];
	/** Every secret handed out, for asserting it is nowhere else. */
	readonly secrets: string[] = [];
	/** Nodes the caller can read, and whether each is a folder. Any other root is 404. */
	readonly readable = new Map<string, 'folder' | 'file'>();
	/** What `caller()` answers. */
	me: Caller = { subject: 'ada', tenantId: '00000000-0000-0000-0000-000000000001', roles: ['member'], scopes: ['rustdrive:read', 'rustdrive:write'], permissions: [] };
	/** Every call, by method name. */
	readonly calls: string[] = [];
	/** Makes the next call to `method` fail with `error`. */
	readonly failNext = new Map<string, unknown>();
	now = () => '2026-12-05T10:00:00Z';
	#next = 1;

	async list(): Promise<AccessKey[]> {
		this.#record('list');
		return [...this.keys].reverse();
	}

	async create(request: NewAccessKey): Promise<CreatedAccessKey> {
		this.#record('create');
		if (isGuestOnly(this.me)) forbidden();
		if (!KINDS.has(request.kind) || !isAccessKeyLabel(request.label)) invalid('Invalid access key.');
		this.#checkRoot(request.rootId);
		const n = this.#next++;
		const key: AccessKey = {
			id: `RDK${String(n).padStart(17, 'A')}`,
			kind: request.kind,
			label: request.label,
			readOnly: request.readOnly ?? false,
			rootId: request.rootId ?? null,
			expiresAt: request.expiresAt ?? null,
			lastUsedAt: null,
			createdAt: this.now()
		};
		const secret = `secret${n}`.padEnd(request.kind === 's3' ? 40 : 32, 'X');
		this.keys.push(key);
		this.secrets.push(secret);
		return { key, secret };
	}

	async revoke(keyId: string): Promise<void> {
		this.#record('revoke');
		const index = this.keys.findIndex((key) => key.id === keyId);
		if (index < 0) notFound();
		this.keys.splice(index, 1);
	}

	async caller(): Promise<Caller> {
		this.#record('caller');
		return this.me;
	}

	#checkRoot(rootId: string | null | undefined): void {
		if (!rootId) return;
		const kind = this.readable.get(rootId) ?? notFound();
		if (kind !== 'folder') invalid('The root must be a folder.');
	}

	#record(method: string): void {
		this.calls.push(method);
		const error = this.failNext.get(method);
		if (error === undefined) return;
		this.failNext.delete(method);
		throw error;
	}
}
