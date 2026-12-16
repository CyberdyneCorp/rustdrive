import { fail, forbidden, invalid, notFound } from '../fakeRules';
import type { RetentionApi } from './RetentionApi';
import {
	allRules,
	INSTALLATION_SOURCE,
	inheritsAll,
	TENANT_SCOPE,
	type EffectiveRetention,
	type RetentionPolicy,
	type RetentionPreview,
	type RetentionRevision,
	type RetentionRules,
	type TrashDays
} from './types';

const HOUR_MS = 3_600_000;
const DELAY_MS = 72 * HOUR_MS;
const INSTALLATION_TRASH_DAYS = 30;

const days = (value: TrashDays) => (value === 'forever' ? Infinity : value);

/** Whether version rules `next` can let go of a version that `now` keeps. */
function versionsGoSooner(now: EffectiveRetention, next: EffectiveRetention): boolean {
	if (!next.versionKeepLast && !next.versionKeepDays) return false;
	if (!now.versionKeepLast && !now.versionKeepDays) return true;
	const fewer = (next.versionKeepLast?.value ?? 0) < (now.versionKeepLast?.value ?? 0);
	return fewer || (next.versionKeepDays?.value ?? 0) < (now.versionKeepDays?.value ?? 0);
}

/**
 * In-memory policies of one organization and of the folders in `folders`, all directly below it,
 * with the server's rules: the nearest scope wins rule by rule, a shortening needs the single-use
 * token of its own preview and waits 72 hours, and any change ends every token.
 */
export class FakeRetentionApi implements RetentionApi {
	readonly calls: string[] = [];
	readonly folders = new Set<string>();
	readonly sent: Array<{ scope: string; rules: RetentionRules; confirmationToken: string | null }> = [];
	isAdmin = true;
	now = Date.parse('2026-12-16T12:00:00Z');
	due = { trashedItems: 12, trashedBytes: 3 * 1024 ** 2, versions: 40, versionBytes: 5 * 1024 ** 3 };
	/** When set, the next call rejects with it. */
	failNext: Error | null = null;
	readonly #inForce = new Map<string, RetentionRevision>();
	readonly #pending = new Map<string, RetentionRevision>();
	readonly #tokens = new Map<string, string>();
	#next = 1;

	/** Puts `rules` in force at once, as a change made in the past. */
	seed(scope: string, rules: Partial<RetentionRules>): void {
		if (scope !== TENANT_SCOPE) this.folders.add(scope);
		this.#inForce.set(scope, this.#revision(allRules(rules), this.now));
	}

	/** Ends every confirmation token, as a change by somebody else does. */
	changeElsewhere(): void {
		this.#tokens.clear();
	}

	async policies(): Promise<RetentionPolicy[]> {
		this.#start('policies');
		const scopes = [...this.folders].filter((scope) => this.#isSet(scope)).sort();
		return [TENANT_SCOPE, ...scopes].map((scope) => this.#view(scope));
	}

	async policy(scope: string): Promise<RetentionPolicy> {
		this.#start('policy', scope);
		return this.#view(scope);
	}

	async preview(scope: string, rules: RetentionRules): Promise<RetentionPreview> {
		this.#start('preview', scope);
		const shortens = this.#shortens(scope, rules);
		const token = `token-${this.#next++}`;
		if (shortens) this.#tokens.set(token, JSON.stringify([scope, rules]));
		return {
			current: this.#view(scope),
			shortens,
			due: { ...this.due },
			effectiveAt: this.#at(shortens ? DELAY_MS : 0),
			...(shortens ? { confirmationToken: token, expiresAt: this.#at(HOUR_MS) } : {})
		};
	}

	async setPolicy(scope: string, rules: RetentionRules, confirmationToken: string | null): Promise<RetentionPolicy> {
		this.#start('setPolicy', scope);
		this.sent.push({ scope, rules, confirmationToken });
		const shortens = this.#shortens(scope, rules);
		if (shortens && this.#tokens.get(confirmationToken ?? '') !== JSON.stringify([scope, rules])) {
			fail(409, 'confirmation_invalid', 'Conflict');
		}
		this.#tokens.clear();
		this.#pending.delete(scope);
		const revision = this.#revision(rules, this.now + (shortens ? DELAY_MS : 0));
		(shortens ? this.#pending : this.#inForce).set(scope, revision);
		return this.#view(scope);
	}

	async cancelPending(scope: string): Promise<RetentionRevision> {
		this.#start('cancelPending', scope);
		const pending = this.#pending.get(scope) ?? notFound();
		this.#pending.delete(scope);
		return pending;
	}

	#start(method: string, scope?: string): void {
		this.calls.push(scope === undefined ? method : `${method}:${scope}`);
		const error = this.failNext;
		this.failNext = null;
		if (error) throw error;
		if (!this.isAdmin) forbidden();
		if (scope === 'a-file') invalid('Bad Request');
		if (scope !== undefined && scope !== TENANT_SCOPE && !this.folders.has(scope)) notFound();
	}

	#isSet(scope: string): boolean {
		return this.#pending.has(scope) || !inheritsAll(allRules(this.#inForce.get(scope)?.rules));
	}

	#shortens(scope: string, rules: RetentionRules): boolean {
		const now = this.#effective(scope, allRules(this.#inForce.get(scope)?.rules));
		const next = this.#effective(scope, rules);
		return days(next.trashDays.value) < days(now.trashDays.value) || versionsGoSooner(now, next);
	}

	#effective(scope: string, own: RetentionRules): EffectiveRetention {
		const tenant = allRules(this.#inForce.get(TENANT_SCOPE)?.rules);
		const levels: Array<[string, RetentionRules]> =
			scope === TENANT_SCOPE ? [[scope, own]] : [[scope, own], [TENANT_SCOPE, tenant]];
		const nearest = (rule: 'versionKeepLast' | 'versionKeepDays') => {
			const level = levels.find(([, rules]) => rules[rule] !== null);
			return level ? { source: level[0], value: level[1][rule]! } : null;
		};
		const trash = levels.find(([, rules]) => rules.trashDays !== null);
		return {
			trashDays: trash
				? { source: trash[0], value: trash[1].trashDays! }
				: { source: INSTALLATION_SOURCE, value: INSTALLATION_TRASH_DAYS },
			versionKeepLast: nearest('versionKeepLast'),
			versionKeepDays: nearest('versionKeepDays')
		};
	}

	#view(scope: string): RetentionPolicy {
		const inForce = this.#inForce.get(scope) ?? null;
		return structuredClone({
			scope,
			inForce,
			pending: this.#pending.get(scope) ?? null,
			effective: this.#effective(scope, allRules(inForce?.rules))
		});
	}

	#revision(rules: RetentionRules, effectiveMs: number): RetentionRevision {
		return {
			revision: this.#next++,
			rules,
			createdAt: this.#at(0),
			createdBy: 'ada',
			effectiveAt: new Date(effectiveMs).toISOString()
		};
	}

	#at(offsetMs: number): string {
		return new Date(this.now + offsetMs).toISOString();
	}
}
