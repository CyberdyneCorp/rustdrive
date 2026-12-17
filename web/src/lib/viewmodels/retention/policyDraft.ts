import type { RetentionRules } from '$lib/models/retention/types';

/** One rule in the editor: inherited, set to the typed number, or (the trash period) forever. */
export interface RuleDraft {
	mode: 'inherit' | 'set' | 'forever';
	value: string;
}

export interface PolicyDraft {
	trashDays: RuleDraft;
	versionKeepLast: RuleDraft;
	versionKeepDays: RuleDraft;
}

export type RuleName = keyof PolicyDraft;

/** The numbers each rule takes, as the server checks them. */
export const RULE_LIMITS: Record<RuleName, { max: number; error: string }> = {
	trashDays: { max: 3650, error: 'Enter a trash period of 1 to 3650 days.' },
	versionKeepLast: { max: 2_147_483_647, error: 'Enter how many of the newest versions to keep, 1 or more.' },
	versionKeepDays: { max: 36_500, error: 'Enter 1 to 36500 days for how long a version is kept.' }
};

function ruleDraft(value: number | 'forever' | null): RuleDraft {
	if (value === null) return { mode: 'inherit', value: '' };
	if (value === 'forever') return { mode: 'forever', value: '' };
	return { mode: 'set', value: String(value) };
}

export function draftOf(rules: RetentionRules): PolicyDraft {
	return {
		trashDays: ruleDraft(rules.trashDays),
		versionKeepLast: ruleDraft(rules.versionKeepLast),
		versionKeepDays: ruleDraft(rules.versionKeepDays)
	};
}

/** The typed number of a rule that is set, or null when it is not one the rule takes. */
function numberOf(name: RuleName, draft: RuleDraft): number | null {
	const text = draft.value.trim();
	const value = Number(text);
	return /^\d+$/.test(text) && value >= 1 && value <= RULE_LIMITS[name].max ? value : null;
}

/** The rules a draft describes, every one of them, or what is wrong with it. */
export function rulesOf(draft: PolicyDraft): { rules: RetentionRules } | { error: string } {
	const number = (name: RuleName) => (draft[name].mode === 'set' ? numberOf(name, draft[name]) : null);
	const wrong = (Object.keys(RULE_LIMITS) as RuleName[]).find(
		(name) => draft[name].mode === 'set' && number(name) === null
	);
	if (wrong) return { error: RULE_LIMITS[wrong].error };
	return {
		rules: {
			trashDays: draft.trashDays.mode === 'forever' ? 'forever' : number('trashDays'),
			versionKeepLast: number('versionKeepLast'),
			versionKeepDays: number('versionKeepDays')
		}
	};
}
