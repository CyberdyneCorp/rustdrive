import { jsonBody, requestJson } from '../drive/request';
import type { ApiFetch } from '../http/apiFetch';
import { ApiError } from '../problem';
import type { AiAdminApi } from './AiAdminApi';
import type { AdminAi } from './types';

const ADMIN_AI_PATH = '/v1/admin/ai';

function nullWhenOff(error: unknown): null {
	if (error instanceof ApiError && error.problem.code === 'ai_off') return null;
	throw error;
}

/** AiAdminApi over the REST API. */
export function httpAiAdminApi(api: ApiFetch): AiAdminApi {
	const send = (init: RequestInit) => requestJson<AdminAi>(api, ADMIN_AI_PATH, { ...init, cache: 'no-store' }).catch(nullWhenOff);
	return {
		status: () => send({}),
		consent: ({ id, noticeSha256 }) => send(jsonBody('PUT', { enabled: true, providerId: id, noticeSha256 })),
		withdraw: () => send(jsonBody('PUT', { enabled: false }))
	};
}
