import type { Schema } from '$lib/api/generated';

/** The permission to place, list and lift legal holds. Being an admin does not imply it. */
export const ADMIN_LEGAL_HOLD = 'drive.admin.legal_hold';

/** The most characters of a hold's name and of a reason, and the most targets of a hold. */
export const MAX_HOLD_NAME = 200;
export const MAX_HOLD_REASON = 2000;
export const MAX_HOLD_TARGETS = 1000;

export type LegalHold = Schema<'LegalHold'>;
/** What to put a hold on: a file or folder, a drive, or a user. */
export type HoldOn = Schema<'HoldOn'>;
/** What a hold is on, as the server answers it: kinds and IDs, never names. */
export type HoldTarget = Schema<'HoldTarget'>;
export type HeldTarget = Schema<'HeldTarget'>;
export type HoldChange = Schema<'HoldChange'>;
export type PlaceHoldRequest = Schema<'PlaceHoldRequest'>;
export type HoldFilter = 'active' | 'all';
