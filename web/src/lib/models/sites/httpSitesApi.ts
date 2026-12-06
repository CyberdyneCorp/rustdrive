import type { ApiFetch } from '../http/apiFetch';
import { notYetAvailable } from '../notYetAvailable';
import type { SitesApi } from './SitesApi';

/**
 * SitesApi over the REST API. A contract stub until W2-WEB-SITES writes the HTTP calls: every
 * method rejects with 501 `not_implemented`, as the server's routes do until W2-SITES-CORE lands.
 */
export function httpSitesApi(_api: ApiFetch): SitesApi {
	return {
		preview: () => notYetAvailable('sites'),
		publish: () => notYetAvailable('sites'),
		get: () => notYetAvailable('sites'),
		unpublish: () => notYetAvailable('sites'),
		list: () => notYetAvailable('sites')
	};
}
