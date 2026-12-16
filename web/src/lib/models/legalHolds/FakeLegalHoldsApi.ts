import type { Page } from '../drive/types';
import { fail, forbidden, invalid, notFound, pageOfItems } from '../fakeRules';
import type { LegalHoldsApi } from './LegalHoldsApi';
import type { HeldTarget, HoldChange, HoldFilter, HoldOn, HoldTarget, LegalHold, PlaceHoldRequest } from './types';

const AT = '2026-12-16T12:00:00Z';

const keyOf = (target: HoldTarget) => target.nodeId ?? target.user;

/** In-memory legal holds with the server's rules, over the nodes, drives and users registered here. */
export class FakeLegalHoldsApi implements LegalHoldsApi {
	readonly calls: string[] = [];
	/** Every node a hold can be on, by ID. */
	readonly nodes = new Map<string, 'file' | 'folder' | 'drive'>();
	/** A drive's root folder, by drive ID. */
	readonly drives = new Map<string, string>();
	readonly users = new Set<string>();
	/** Nodes a permanent delete had started on when a hold is placed. */
	readonly deleting = new Set<string>();
	isHolder = true;
	pageSize = 100;
	/** When set, the next call rejects with it. */
	failNext: Error | null = null;
	readonly #holds: LegalHold[] = [];
	readonly #targets = new Map<string, HeldTarget[]>();
	#next = 1;

	/** Adds a target as a move out of a held folder does. */
	derive(holdId: string, target: HoldTarget): void {
		this.#targets.get(holdId)!.push({ target, derived: true, addedAt: AT, addedBy: 'bob' });
		this.#hold(holdId).derivedTargets += 1;
	}

	async holds(filter: HoldFilter, pageToken?: string): Promise<Page<LegalHold>> {
		this.#start(`holds:${filter}`);
		const listed = this.#holds.filter((hold) => filter === 'all' || !hold.release);
		return structuredClone(pageOfItems(listed, this.pageSize, pageToken));
	}

	async targets(holdId: string, pageToken?: string): Promise<Page<HeldTarget>> {
		this.#start(`targets:${holdId}`);
		this.#hold(holdId);
		return structuredClone(pageOfItems(this.#targets.get(holdId)!, this.pageSize, pageToken));
	}

	async place({ name, reason, targets }: PlaceHoldRequest): Promise<HoldChange> {
		this.#start('place');
		if (!name.trim() || !reason.trim() || targets.length === 0) invalid('Bad Request');
		const resolved = targets.map((on) => this.#resolve(on));
		const id = `hold-${this.#next++}`;
		this.#holds.unshift({ id, name, reason, placedAt: AT, placedBy: 'ada', release: null, targets: 0, derivedTargets: 0 });
		this.#targets.set(id, []);
		return this.#extend(id, resolved);
	}

	async addTargets(holdId: string, targets: HoldOn[]): Promise<HoldChange> {
		this.#start(`addTargets:${holdId}`);
		if (this.#hold(holdId).release) fail(409, 'conflict', 'Conflict');
		return this.#extend(holdId, targets.map((on) => this.#resolve(on)));
	}

	async release(holdId: string, reason: string, confirmName: string): Promise<LegalHold> {
		this.#start(`release:${holdId}`);
		const hold = this.#hold(holdId);
		if (confirmName.trim() !== hold.name || !reason.trim()) invalid('Bad Request');
		if (hold.release) fail(409, 'conflict', 'Conflict');
		hold.release = { at: AT, by: 'ada', reason };
		return structuredClone(hold);
	}

	#extend(holdId: string, targets: HoldTarget[]): HoldChange {
		const hold = this.#hold(holdId);
		const held = this.#targets.get(holdId)!;
		const added = targets.filter((target) => !held.some((h) => keyOf(h.target) === keyOf(target)));
		held.push(...added.map((target) => ({ target, derived: false, addedAt: AT, addedBy: 'ada' })));
		hold.targets += added.length;
		const partlyDeleted = added.filter((target) => this.deleting.has(target.nodeId ?? ''));
		return structuredClone({ hold, added, partlyDeleted });
	}

	#resolve(on: HoldOn): HoldTarget {
		if ('user' in on) {
			if (!this.users.has(on.user)) fail(422, 'invalid_subject', 'Unprocessable Entity');
			return { kind: 'user', user: on.user };
		}
		const nodeId = 'driveId' in on ? this.drives.get(on.driveId) : on.nodeId;
		const kind = this.nodes.get(nodeId ?? '') ?? notFound();
		return { kind, nodeId };
	}

	#hold(holdId: string): LegalHold {
		return this.#holds.find((hold) => hold.id === holdId) ?? notFound();
	}

	#start(call: string): void {
		this.calls.push(call);
		const error = this.failNext;
		this.failNext = null;
		if (error) throw error;
		if (!this.isHolder) forbidden();
	}
}
