import type { ApiFetch } from '../http/apiFetch';
import { notYetAvailable } from '../notYetAvailable';
import type { StorageApi } from './StorageApi';

/**
 * StorageApi over the REST API. A contract stub until W2-WEB-STORAGE writes the HTTP calls:
 * every method rejects with 501 `not_implemented`, as the server's routes do until W2-IPFS-PIN
 * and W2-ARCHIVE land.
 */
export function httpStorageApi(_api: ApiFetch): StorageApi {
	return {
		storage: () => notYetAvailable('storage'),
		pin: () => notYetAvailable('storage'),
		unpin: () => notYetAvailable('storage'),
		estimate: () => notYetAvailable('storage'),
		archive: () => notYetAvailable('storage')
	};
}
