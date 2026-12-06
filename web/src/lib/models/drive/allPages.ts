import type { ApiFetch } from '../http/apiFetch';
import { requestJson, withQuery } from './request';

/** A list endpoint's answer: the items under `key` and the token of the next page. */
type Page<K extends string, T> = Record<K, T[]> & { nextPageToken?: string | null };

/** Reads every page of a list endpoint answering `{ [key]: T[], nextPageToken }`, `pageSize` at a time. */
export async function allPages<K extends string, T>(api: ApiFetch, path: string, key: K, pageSize: number): Promise<T[]> {
	const items: T[] = [];
	let pageToken: string | undefined;
	do {
		const page = await requestJson<Page<K, T>>(api, withQuery(path, { pageSize, pageToken }));
		items.push(...page[key]);
		pageToken = page.nextPageToken ?? undefined;
	} while (pageToken);
	return items;
}
