import type { ApiFetch } from '../http/apiFetch';
import { notYetAvailable } from '../notYetAvailable';
import type { CreditsApi } from './CreditsApi';

/**
 * CreditsApi over the REST API. A contract stub until W2-WEB-STORAGE writes the HTTP call: it
 * rejects with 501 `not_implemented`, as the server's route does until W2-ARCHIVE lands.
 */
export function httpCreditsApi(_api: ApiFetch): CreditsApi {
	return {
		get: () => notYetAvailable('credits')
	};
}
