import { describe, expect, it } from 'vitest';
import { ApiError, apiErrorFromResponse } from '../problem';
import { hookRejectionReason } from './hookRejection';

const problemResponse = (status: number, body: Record<string, unknown>) =>
	new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/problem+json' } });

describe('hookRejectionReason', () => {
	it("reads the hook's reason from a 422 hook_rejected problem", async () => {
		const error = await apiErrorFromResponse(
			problemResponse(422, { title: 'Upload rejected', status: 422, code: 'hook_rejected', reason: 'executables are not allowed' })
		);
		expect(hookRejectionReason(error)).toBe('executables are not allowed');
	});

	it('falls back to the title when the problem carries no reason', async () => {
		const error = await apiErrorFromResponse(problemResponse(422, { title: 'Upload rejected', status: 422, code: 'hook_rejected', reason: ' ' }));
		expect(hookRejectionReason(error)).toBe('Upload rejected');
	});

	it('is null for every other failure', async () => {
		const other = await apiErrorFromResponse(problemResponse(422, { title: 'Too deep', status: 422, code: 'depth_limit', reason: 'x' }));
		expect(hookRejectionReason(other)).toBeNull();
		expect(hookRejectionReason(new ApiError({ title: 'Gone', status: 404 }))).toBeNull();
		expect(hookRejectionReason(new TypeError('offline'))).toBeNull();
		expect(hookRejectionReason(null)).toBeNull();
	});
});
