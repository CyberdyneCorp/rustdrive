import type { PublicFileRequest } from '$lib/api/public';

/** What the limit checks look at of a picked file. */
export interface CandidateFile {
	name: string;
	size: number;
	/** The browser's declared MIME type; empty when it does not know. */
	type: string;
}

/** What this visitor already sent, or queued, in this session. */
export interface SessionTotals {
	files: number;
	bytes: number;
}

/** Why a file is refused before upload, with the limit it breaks. */
export type LimitViolation =
	| { kind: 'too-large'; maxFileBytes: number }
	| { kind: 'too-many'; maxFiles: number }
	| { kind: 'total-too-large'; maxTotalBytes: number }
	| { kind: 'type-not-allowed'; allowed: string[] };

/** `type/subtype` without parameters, lower case. */
function essence(mimeType: string): string {
	return mimeType.split(';')[0]!.trim().toLowerCase();
}

/** `image/*` matches any image type; anything else must match exactly. */
export function mimeAllowed(mimeType: string, allowed: readonly string[]): boolean {
	const type = essence(mimeType);
	return allowed.some((pattern) => {
		const wanted = essence(pattern);
		return wanted.endsWith('/*') ? type.startsWith(wanted.slice(0, -1)) : type === wanted;
	});
}

function typeViolation(file: CandidateFile, allowed: string[]): LimitViolation | null {
	// The server checks the content, not the declared type. A file the browser cannot type is
	// left to the server; one it declares as something else is refused here.
	if (allowed.length === 0 || file.type === '' || mimeAllowed(file.type, allowed)) return null;
	return { kind: 'type-not-allowed', allowed };
}

/**
 * The server's file-request limits, applied before upload so a file that would be refused is
 * never sent: the per-file size, the file count and the total size (counting what
 * this session already sent or queued), and the allowed types. The server checks them again, and
 * counts uploads from other visitors too, so passing here does not promise acceptance.
 */
export function checkLimits(request: PublicFileRequest, file: CandidateFile, totals: SessionTotals): LimitViolation | null {
	const { maxFileBytes, maxFiles, maxTotalBytes } = request;
	if (maxFileBytes != null && file.size > maxFileBytes) return { kind: 'too-large', maxFileBytes };
	if (maxFiles != null && totals.files >= maxFiles) return { kind: 'too-many', maxFiles };
	if (maxTotalBytes != null && totals.bytes + file.size > maxTotalBytes) return { kind: 'total-too-large', maxTotalBytes };
	return typeViolation(file, request.allowedMimeTypes);
}
