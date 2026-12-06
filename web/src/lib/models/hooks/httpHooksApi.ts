import type { Schema } from '$lib/api/generated';
import { jsonBody, requestEmpty, requestJson, segment, withQuery } from '../drive/request';
import type { ApiFetch } from '../http/apiFetch';
import type { HooksApi } from './HooksApi';

/** The largest page the hook list endpoints serve. */
export const HOOK_PAGE_SIZE = 1000;
/** How many of a component's newest runs `runs()` reads: the server's default page. */
export const RUN_PAGE_SIZE = 100;

/** Reads every page of a list endpoint answering `{ [key]: T[], nextPageToken }`. */
async function allPages<K extends string, T>(api: ApiFetch, path: string, key: K): Promise<T[]> {
	const items: T[] = [];
	let pageToken: string | undefined;
	do {
		const page = await requestJson<Record<K, T[]> & { nextPageToken?: string | null }>(
			api,
			withQuery(path, { pageSize: HOOK_PAGE_SIZE, pageToken })
		);
		items.push(...page[key]);
		pageToken = page.nextPageToken ?? undefined;
	} while (pageToken);
	return items;
}

/** A request whose body is raw bytes of `contentType`. */
function bytesBody(content: Blob, contentType: string): RequestInit {
	return { method: 'POST', headers: { 'Content-Type': contentType }, body: content };
}

/** HooksApi over the REST API (`/v1/hooks`, `/v1/hook-bindings`). */
export function httpHooksApi(api: ApiFetch): HooksApi {
	const component = (componentId: string) => `/v1/hooks/${segment(componentId)}`;
	const binding = (bindingId: string) => `/v1/hook-bindings/${segment(bindingId)}`;

	return {
		upload: (name, wasm) => requestJson(api, withQuery('/v1/hooks', { name }), bytesBody(wasm, 'application/wasm')),
		components: () => allPages<'components', Schema<'HookComponent'>>(api, '/v1/hooks', 'components'),
		component: (componentId) => requestJson(api, component(componentId)),
		test(componentId, sample) {
			const path = withQuery(`${component(componentId)}/test`, { name: sample.name, mimeType: sample.mimeType || undefined });
			return requestJson(api, path, bytesBody(sample.content, 'application/octet-stream'));
		},
		async runs(componentId) {
			const path = withQuery(`${component(componentId)}/runs`, { pageSize: RUN_PAGE_SIZE });
			return (await requestJson<Schema<'HookRunList'>>(api, path)).runs;
		},
		bindings: () => allPages<'bindings', Schema<'HookBinding'>>(api, '/v1/hook-bindings', 'bindings'),
		createBinding: (input) => requestJson(api, '/v1/hook-bindings', jsonBody('POST', input)),
		updateBinding: (bindingId, patch) => requestJson(api, binding(bindingId), jsonBody('PATCH', patch)),
		removeBinding: (bindingId) => requestEmpty(api, binding(bindingId), { method: 'DELETE' })
	};
}
