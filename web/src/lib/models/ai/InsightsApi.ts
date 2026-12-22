import type { InsightsAnswer } from './types';

/**
 * A file's AI insights (`/v1/files/{fileId}/insights`). "None yet" and "off" are answers;
 * failures reject with ApiError. Nothing of an answer is kept by the client or the HTTP cache.
 */
export interface InsightsApi {
	/** Reads them; asks for nothing. */
	read(fileId: string, signal?: AbortSignal): Promise<InsightsAnswer>;
	/** Asks for them, which sends the file to the organization's provider unless they exist. */
	request(fileId: string): Promise<InsightsAnswer>;
	/** Deletes them, for every file with the same content; 409 while they are being made. */
	remove(fileId: string): Promise<void>;
}
