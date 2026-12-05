import type { Page } from '../drive/types';
import { ApiError } from '../problem';
import type { CreateFileRequest, CreatedFileRequest, FileRequest, FileRequestPatch, FileRequestsApi } from './FileRequestsApi';

const AT = '2026-12-01T10:00:00Z';

const notFound = () => new ApiError({ status: 404, code: 'not_found', title: 'Not found.' });

/** In-memory file requests. Like the server, only `createFileRequest` returns a URL and token. */
export class FakeFileRequestsApi implements FileRequestsApi {
	readonly requests: FileRequest[] = [];
	readonly calls: string[] = [];
	readonly failNext = new Map<string, unknown>();
	urlPrefix = '/r/';
	#next = 1;

	async listFileRequests(folderId: string): Promise<Page<FileRequest>> {
		this.#enter('listFileRequests', folderId);
		return { items: this.requests.filter((request) => request.folderId === folderId) };
	}

	async createFileRequest(folderId: string, body: CreateFileRequest): Promise<CreatedFileRequest> {
		this.#enter('createFileRequest', folderId);
		const n = this.#next++;
		const request: FileRequest = {
			id: `request-${n}`,
			folderId,
			title: body.title,
			instructions: body.instructions ?? null,
			allowedMimeTypes: body.allowedMimeTypes ?? [],
			maxFileBytes: body.maxFileBytes ?? null,
			maxFiles: body.maxFiles ?? null,
			maxTotalBytes: body.maxTotalBytes ?? null,
			requireSignIn: body.requireSignIn ?? false,
			expiresAt: body.expiresAt ?? null,
			uploadCount: 0,
			totalBytes: 0,
			createdAt: AT,
			createdBy: 'ada'
		};
		this.requests.unshift(request);
		const token = `token-${n}`;
		return { request, token, url: `${this.urlPrefix}${token}` };
	}

	async updateFileRequest(requestId: string, patch: FileRequestPatch): Promise<FileRequest> {
		this.#enter('updateFileRequest', requestId);
		const index = this.#index(requestId);
		const { closed, ...settings } = patch;
		const current = this.requests[index]!;
		const defined = Object.fromEntries(Object.entries(settings).filter(([, value]) => value !== undefined && value !== null));
		const updated: FileRequest = { ...current, ...defined, closedAt: closed ? AT : current.closedAt };
		this.requests[index] = updated;
		return updated;
	}

	async deleteFileRequest(requestId: string): Promise<void> {
		this.#enter('deleteFileRequest', requestId);
		this.requests.splice(this.#index(requestId), 1);
	}

	#index(requestId: string): number {
		const index = this.requests.findIndex((request) => request.id === requestId);
		if (index < 0) throw notFound();
		return index;
	}

	#enter(method: string, arg: string): void {
		this.calls.push(`${method}:${arg}`);
		const failure = this.failNext.get(method);
		if (failure === undefined) return;
		this.failNext.delete(method);
		throw failure;
	}
}
