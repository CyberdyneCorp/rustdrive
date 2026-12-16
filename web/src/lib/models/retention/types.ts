import type { Schema } from '$lib/api/generated';

/** The permission that lets an admin read and change retention policies. */
export const ADMIN_RETENTION = 'drive.admin.retention';

/** The scope of the organization's own policy; every other scope is a folder's ID. */
export const TENANT_SCOPE = 'tenant';
/** The source of a rule no policy sets. */
export const INSTALLATION_SOURCE = 'installation';

export type TrashDays = Schema<'TrashDays'>;
/**
 * A scope's rules, each named: a change replaces all of them, and one that is left out is
 * inherited from then on, so the client never sends a partial set. `null` means inherited.
 */
export type RetentionRules = Required<Schema<'RetentionRules'>>;
export type RetentionPolicy = Schema<'RetentionPolicy'>;
export type RetentionPreview = Schema<'RetentionPreview'>;
export type RetentionRevision = Schema<'RetentionRevision'>;
export type EffectiveRetention = Schema<'EffectiveRetention'>;

/** Every rule of `rules`, with the absent ones as `null`. */
export function allRules(rules: Schema<'RetentionRules'> | null | undefined): RetentionRules {
	return {
		trashDays: rules?.trashDays ?? null,
		versionKeepLast: rules?.versionKeepLast ?? null,
		versionKeepDays: rules?.versionKeepDays ?? null
	};
}

export function sameRules(a: RetentionRules, b: RetentionRules): boolean {
	return (
		a.trashDays === b.trashDays && a.versionKeepLast === b.versionKeepLast && a.versionKeepDays === b.versionKeepDays
	);
}

/** Whether every rule is inherited: saving such rules removes the policy. */
export function inheritsAll(rules: RetentionRules): boolean {
	return sameRules(rules, allRules(null));
}
