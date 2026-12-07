import type { Credits } from './types';

/**
 * The tenant's Arweave credits (`GET /v1/admin/credits`): a tenant admin's view. Failures reject
 * with ApiError: 403 for callers without the admin scope or role. Operators grant credits outside
 * the web app (`rustdrive admin credits grant`).
 */
export interface CreditsApi {
	get(pageToken?: string): Promise<Credits>;
}
