import type { Page } from '../drive/types';
import { ApiError } from '../problem';
import type { CreateLink, CreatedShareLink, LinksApi, ShareLink } from './LinksApi';

const AT = '2026-12-01T10:00:00Z';

/**
 * In-memory share links. Like the server, only `createLink` returns a URL and token; the list
 * carries the links' settings only. A revoked link stays listed with `revokedAt`.
 */
export class FakeLinksApi implements LinksApi {
	readonly links: ShareLink[] = [];
	readonly calls: string[] = [];
	readonly failNext = new Map<string, unknown>();
	/** The URL the server answers with; relative without `links.public_base_url`. */
	urlPrefix = '/s/';
	#next = 1;

	async listLinks(fileId: string): Promise<Page<ShareLink>> {
		this.#enter('listLinks', fileId);
		return { items: this.links.filter((link) => link.fileId === fileId) };
	}

	async createLink(fileId: string, request: CreateLink): Promise<CreatedShareLink> {
		this.#enter('createLink', fileId);
		const n = this.#next++;
		const link: ShareLink = {
			id: `link-${n}`,
			fileId,
			role: request.role,
			expiresAt: request.expiresAt ?? null,
			maxDownloads: request.maxDownloads ?? null,
			hasPassword: !!request.password,
			downloads: 0,
			createdAt: AT,
			createdBy: 'ada'
		};
		this.links.unshift(link);
		const token = `token-${n}`;
		return { link, token, url: `${this.urlPrefix}${token}` };
	}

	async revokeLink(linkId: string): Promise<void> {
		this.#enter('revokeLink', linkId);
		const index = this.links.findIndex((link) => link.id === linkId);
		if (index < 0) throw new ApiError({ status: 404, code: 'not_found', title: 'Not found.' });
		this.links[index] = { ...this.links[index]!, revokedAt: AT };
	}

	#enter(method: string, arg: string): void {
		this.calls.push(`${method}:${arg}`);
		const failure = this.failNext.get(method);
		if (failure === undefined) return;
		this.failNext.delete(method);
		throw failure;
	}
}
