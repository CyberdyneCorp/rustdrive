import type { Schema } from '$lib/api/generated';
import { requestEmpty, segment } from '../drive/request';
import type { ApiFetch } from '../http/apiFetch';
import { ApiError, parseRetryAfter } from '../problem';
import type { InsightsApi } from './InsightsApi';
import type { Insights, InsightsAnswer, InsightsProgress } from './types';

/** The waits of the API's own `Retry-After`, for an answer that arrives without the header. */
const DEFAULT_RETRY_SECONDS: Record<InsightsProgress, number> = { making: 2, waiting: 60 };

async function answerOf(response: Response): Promise<InsightsAnswer> {
	if (response.status !== 202) return { kind: 'ready', insights: (await response.json()) as Insights };
	const { state } = (await response.json()) as Schema<'InsightsPending'>;
	const wait = parseRetryAfter(response.headers.get('retry-after'), Date.now());
	return { kind: 'pending', state, retryAfterSeconds: wait ?? DEFAULT_RETRY_SECONDS[state] };
}

/** 404 `ai_off` and `no_insights` are answers; every other failure rejects. */
function answerOfError(error: unknown): InsightsAnswer {
	if (!(error instanceof ApiError) || error.status !== 404) throw error;
	if (error.problem.code === 'ai_off') return { kind: 'off' };
	if (error.problem.code !== 'no_insights') throw error;
	const { reason } = error.body;
	return {
		kind: 'none',
		reason: typeof reason === 'string' ? reason : null,
		retryAfterSeconds: error.retryAfterSeconds ?? 0
	};
}

/** InsightsApi over the REST API. */
export function httpInsightsApi(api: ApiFetch): InsightsApi {
	const path = (fileId: string) => `/v1/files/${segment(fileId)}/insights`;
	const ask = (fileId: string, init: RequestInit) =>
		api(path(fileId), { ...init, headers: { Accept: 'application/json' }, cache: 'no-store' }).then(answerOf, answerOfError);
	return {
		read: (fileId, signal) => ask(fileId, { signal }),
		request: (fileId) => ask(fileId, { method: 'POST' }),
		remove: (fileId) => requestEmpty(api, path(fileId), { method: 'DELETE' })
	};
}
