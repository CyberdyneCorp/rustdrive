import type { ApiFetch } from '../http/apiFetch';
import { segment, withQuery } from './request';

/** Hands downloaded bytes to the browser to save under `name`. */
export type SaveFile = (content: Blob, name: string) => void;

export interface Downloader {
	/** Downloads a file's current version, or `versionId`, and saves it as `name`. */
	download(fileId: string, name: string, versionId?: string): Promise<void>;
}

/**
 * Downloads through the streamed content endpoint. The request carries the bearer token, so the
 * browser cannot follow a plain link; the response is collected into a Blob and then saved.
 */
export function createDownloader(api: ApiFetch, save: SaveFile): Downloader {
	return {
		async download(fileId, name, versionId) {
			const response = await api(withQuery(`/v1/files/${segment(fileId)}/content`, { versionId }));
			save(await response.blob(), name);
		}
	};
}

/** Saves through a temporary object URL and a `download` link. */
export function browserSaveFile(doc: Document, urls: Pick<typeof URL, 'createObjectURL' | 'revokeObjectURL'> = URL): SaveFile {
	return (content, name) => {
		const href = urls.createObjectURL(content);
		const link = doc.createElement('a');
		link.href = href;
		link.download = name;
		link.rel = 'noopener';
		doc.body.append(link);
		link.click();
		link.remove();
		// The click has started the download; the URL is not needed after this task.
		setTimeout(() => urls.revokeObjectURL(href), 0);
	};
}
