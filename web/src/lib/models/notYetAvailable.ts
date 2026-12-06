import { ApiError } from './problem';

/** Rejects like a 501 contract stub of the API: for clients whose HTTP calls land later. */
export function notYetAvailable(area: string): Promise<never> {
	return Promise.reject(
		new ApiError({ status: 501, code: 'not_implemented', title: `The ${area} API is not available yet.` })
	);
}
