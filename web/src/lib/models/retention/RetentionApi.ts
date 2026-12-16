import type { RetentionPolicy, RetentionPreview, RetentionRevision, RetentionRules } from './types';

/**
 * Retention policies (`/v1/admin/retention/policies*`). Every call needs `rustdrive:admin` and
 * `drive.admin.retention` (403 otherwise). Failures reject with ApiError: 404 for a folder the
 * organization does not have, 400 for an ID that is not a folder's.
 */
export interface RetentionApi {
	/** The organization's own scope first, always, then every folder with a policy. */
	policies(): Promise<RetentionPolicy[]>;
	/** What applies in a scope, also where it has no policy of its own. */
	policy(scope: string): Promise<RetentionPolicy>;
	/** What a change would do; changes nothing. */
	preview(scope: string, rules: RetentionRules): Promise<RetentionPreview>;
	/**
	 * Replaces all the scope's rules. A change that can delete something sooner needs the token of
	 * its preview (409 `confirmation_invalid`) and waits for its time as `pending`.
	 */
	setPolicy(scope: string, rules: RetentionRules, confirmationToken: string | null): Promise<RetentionPolicy>;
	/** Cancels the change that waits for its time; 404 when none does. */
	cancelPending(scope: string): Promise<RetentionRevision>;
}
