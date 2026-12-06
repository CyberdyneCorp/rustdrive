import type { ApiFetch } from '../http/apiFetch';
import { notYetAvailable } from '../notYetAvailable';
import type { HooksApi } from './HooksApi';

/**
 * HooksApi over the REST API. A contract stub until W2-WEB-ADMIN writes the HTTP calls: every
 * method rejects with 501 `not_implemented`, as the server's routes do until W2-HOOK-ADMIN lands.
 */
export function httpHooksApi(_api: ApiFetch): HooksApi {
	return {
		upload: () => notYetAvailable('hooks'),
		components: () => notYetAvailable('hooks'),
		component: () => notYetAvailable('hooks'),
		test: () => notYetAvailable('hooks'),
		runs: () => notYetAvailable('hooks'),
		bindings: () => notYetAvailable('hooks'),
		createBinding: () => notYetAvailable('hooks'),
		updateBinding: () => notYetAvailable('hooks'),
		removeBinding: () => notYetAvailable('hooks')
	};
}
