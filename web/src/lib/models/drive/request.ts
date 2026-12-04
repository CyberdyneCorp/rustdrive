import type { ApiFetch } from '../http/apiFetch';

export type QueryValue = string | number | boolean | undefined;

/** Appends the defined `params` to `path` as a query string. */
export function withQuery(path: string, params: Record<string, QueryValue>): string {
	const query = new URLSearchParams();
	for (const [name, value] of Object.entries(params)) {
		if (value !== undefined) query.set(name, String(value));
	}
	const search = query.toString();
	return search === '' ? path : `${path}?${search}`;
}

/** Encodes one path segment, such as an ID taken from the URL. */
export function segment(value: string): string {
	return encodeURIComponent(value);
}

/** Sends a request and parses its JSON body. */
export async function requestJson<T>(api: ApiFetch, path: string, init?: RequestInit): Promise<T> {
	const response = await api(path, withJsonAccept(init));
	return (await response.json()) as T;
}

/** Sends a request whose answer has no body the caller needs. */
export async function requestEmpty(api: ApiFetch, path: string, init?: RequestInit): Promise<void> {
	await api(path, withJsonAccept(init));
}

/** A request with a JSON body. */
export function jsonBody(method: string, body: unknown): RequestInit {
	return { method, headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) };
}

function withJsonAccept(init: RequestInit | undefined): RequestInit {
	const headers = new Headers(init?.headers);
	if (!headers.has('Accept')) headers.set('Accept', 'application/json');
	return { ...init, headers };
}
