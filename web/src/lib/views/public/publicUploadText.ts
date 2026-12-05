import type { PublicFileRequest } from '$lib/api/public';
import type { LimitViolation } from '$lib/models/sharing/fileRequestLimits';
import { formatDate, formatSize } from '../drive/driveFormat';

const files = (count: number) => (count === 1 ? '1 file' : `${count} files`);

/** Why a file was refused before upload, naming the limit. */
export function describeViolation(violation: LimitViolation): string {
	switch (violation.kind) {
		case 'too-large':
			return `Larger than the ${formatSize(violation.maxFileBytes)} limit per file.`;
		case 'too-many':
			return `This request accepts at most ${files(violation.maxFiles)}.`;
		case 'total-too-large':
			return `Would pass the ${formatSize(violation.maxTotalBytes)} limit for all files together.`;
		case 'type-not-allowed':
			return `Not an allowed type. Allowed: ${violation.allowed.join(', ')}.`;
	}
}

/** The request's limits, one line each; empty without limits. */
export function describeLimits(request: PublicFileRequest): string[] {
	const lines: string[] = [];
	if (request.maxFileBytes != null) lines.push(`Up to ${formatSize(request.maxFileBytes)} per file`);
	if (request.maxFiles != null) lines.push(`Up to ${files(request.maxFiles)}`);
	if (request.maxTotalBytes != null) lines.push(`Up to ${formatSize(request.maxTotalBytes)} in total`);
	if (request.allowedMimeTypes.length > 0) lines.push(`Allowed types: ${request.allowedMimeTypes.join(', ')}`);
	if (request.expiresAt) lines.push(`Open until ${formatDate(request.expiresAt)}`);
	return lines;
}
