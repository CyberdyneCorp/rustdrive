import type { Page } from '../drive/types';
import type { HeldTarget, HoldChange, HoldFilter, HoldOn, LegalHold, PlaceHoldRequest } from './types';

/**
 * Legal holds (`/v1/admin/legal-holds*`). Every call needs `rustdrive:admin` and
 * `drive.admin.legal_hold` (403 otherwise); nothing else in the API shows a hold. Failures reject
 * with ApiError: 404 for an unknown hold or target, 422 `invalid_subject` for a user who never
 * signed in to the organization, 409 `conflict` for a hold that is lifted already.
 */
export interface LegalHoldsApi {
	/** Newest first. */
	holds(filter: HoldFilter, pageToken?: string): Promise<Page<LegalHold>>;
	/** What a hold is on, oldest first. */
	targets(holdId: string, pageToken?: string): Promise<Page<HeldTarget>>;
	/** The targets are covered once this answers; `partlyDeleted` names those a delete had started on. */
	place(request: PlaceHoldRequest): Promise<HoldChange>;
	addTargets(holdId: string, targets: HoldOn[]): Promise<HoldChange>;
	/** Lifts the hold for good; `confirmName` is its name as typed. */
	release(holdId: string, reason: string, confirmName: string): Promise<LegalHold>;
}
