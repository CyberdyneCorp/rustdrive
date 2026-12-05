import { segment } from '../drive/request';
import type { ApiFetch } from '../http/apiFetch';

/** Reads a file's current content for a preview. Failures reject with ApiError. */
export interface FileContent {
	read(fileId: string, signal?: AbortSignal): Promise<Blob>;
}

/** FileContent over the streamed download endpoint, the same one downloads use. */
export function httpFileContent(api: ApiFetch): FileContent {
	return {
		async read(fileId, signal) {
			const response = await api(`/v1/files/${segment(fileId)}/content`, { signal });
			return response.blob();
		}
	};
}

/** Object URLs for downloaded content (`blob:`), which the CSP allows for images and media. */
export interface ObjectUrls {
	create(content: Blob): string;
	revoke(url: string): void;
}

export const browserObjectUrls: ObjectUrls = {
	create: (content) => URL.createObjectURL(content),
	revoke: (url) => URL.revokeObjectURL(url)
};
