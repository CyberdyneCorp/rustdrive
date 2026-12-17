import type { HoldTarget } from '$lib/models/legalHolds/types';
import type { RetentionRules, TrashDays } from '$lib/models/retention/types';
import type { HoldNotice } from '$lib/viewmodels/retention/LegalHoldsVM.svelte';
import type { PolicyNotice } from '$lib/viewmodels/retention/RetentionPoliciesVM.svelte';
import { formatSize } from '../drive/driveFormat';

export const TRASH_PERIOD = 'Trash period';
export const KEEP_LAST = 'Newest versions kept';
export const KEEP_DAYS = 'Days a version is kept';

export const POLICY_NOTICES: Record<PolicyNotice, string> = {
	saved: 'Policy saved. It applies now.',
	scheduled: 'Change confirmed. It waits for its time; until then the current rules apply and you can cancel it.',
	cancelled: 'Change cancelled. The current rules stay.',
	not_waiting: 'No change was waiting. The list now shows the current rules.'
};

const TARGET_KINDS: Record<HoldTarget['kind'], string> = { file: 'File', folder: 'Folder', drive: 'Drive', user: 'User' };

/** `1 version`, `3 versions`. */
export function count(n: number, one: string): string {
	return `${n} ${one}${n === 1 ? '' : 's'}`;
}

export function trashText(value: TrashDays): string {
	return value === 'forever' ? 'Forever' : count(value, 'day');
}

/** A scope's own rules on one line, for a change that waits; a rule it leaves open is said to be. */
export function rulesText(rules: RetentionRules): string {
	const rule = (label: string, value: string | null) => `${label}: ${value ?? 'not set here'}`;
	return [
		rule(TRASH_PERIOD, rules.trashDays === null ? null : trashText(rules.trashDays)),
		rule(KEEP_LAST, rules.versionKeepLast === null ? null : String(rules.versionKeepLast)),
		rule(KEEP_DAYS, rules.versionKeepDays === null ? null : String(rules.versionKeepDays))
	].join(' · ');
}

/** How much a shortening would delete. An upper bound, as the server counts it. */
export function dueText(due: { trashedItems: number; trashedBytes: number; versions: number; versionBytes: number }): string {
	const items = `${count(due.trashedItems, 'trashed item')} (${formatSize(due.trashedBytes)})`;
	const versions = `${count(due.versions, 'old version')} (${formatSize(due.versionBytes)})`;
	return `If it applied now, up to ${items} and ${versions} would be due for deletion.`;
}

export function targetText(target: HoldTarget): string {
	return `${TARGET_KINDS[target.kind]} ${target.user ?? target.nodeId ?? ''}`;
}

/** How many targets a hold has; those that moves added are counted apart. */
export function targetsText(hold: { targets: number; derivedTargets: number }): string {
	const added = count(hold.targets, 'target');
	return hold.derivedTargets > 0 ? `${added}, ${hold.derivedTargets} added by moves` : added;
}

export function holdNoticeText(notice: HoldNotice): string {
	if (notice.kind === 'placed') return `Hold “${notice.name}” placed on ${count(notice.added, 'target')}.`;
	if (notice.kind === 'extended') return `${count(notice.added, 'target')} added to hold “${notice.name}”.`;
	return `Hold “${notice.name}” lifted. Automatic deletion leaves its content alone for 7 more days; a person can delete it now, unless another hold is on it.`;
}

