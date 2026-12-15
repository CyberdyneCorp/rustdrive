import type { PlanStatus } from '$lib/models/usage/types';
import { formatSize } from '../drive/driveFormat';

/** How the plan was resolved, for people. */
export const PLAN_STATUS: Record<PlanStatus, string> = {
	entitled: 'From the organization entitlement',
	operator: 'Set by the operator',
	fallback: 'Fallback plan',
	unknown_plan: 'Entitlement names an unknown plan',
	unauthorized: 'Sync refused; cached plan in use'
};

/** A size, or the word for no limit. */
export function sizeOrNone(bytes: number | null | undefined, none: string): string {
	return bytes === null || bytes === undefined ? none : formatSize(bytes);
}
