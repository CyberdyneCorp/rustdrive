/**
 * What the phase-3 HTTP clients reject with until their area is mapped to the API. Each area's
 * owning stream replaces its stub; until then only the fakes implement the interfaces.
 */
export class NotWiredError extends Error {
	override name = 'NotWiredError';

	constructor(area: string) {
		super(`The ${area} API client is not wired yet.`);
	}
}

/** A method of a not-yet-wired HTTP client: always rejects with NotWiredError. */
export function notWired(area: string): () => Promise<never> {
	return () => Promise.reject(new NotWiredError(area));
}
