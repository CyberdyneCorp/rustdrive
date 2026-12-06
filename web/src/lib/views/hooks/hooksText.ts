import type { HookBindingFilter, HookOutcome, HookBindingTrigger } from '$lib/models/hooks/types';
import { formatSize } from '../drive/driveFormat';

export const TRIGGER_LABELS: Record<HookBindingTrigger | 'test', string> = {
	pre_commit: 'Before commit (can reject)',
	post_commit: 'After commit',
	test: 'Test'
};

export const OUTCOME_LABELS: Record<HookOutcome, string> = {
	accepted: 'Accepted',
	rejected: 'Rejected',
	completed: 'Completed',
	failed: 'Failed',
	trapped: 'Trapped',
	timeout: 'Timed out',
	limit_exceeded: 'Limit exceeded',
	crashed: 'Crashed'
};

const LOG_LEVELS = ['trace', 'debug', 'info', 'warn', 'error'];

export function logLevel(level: number): string {
	return LOG_LEVELS[level] ?? `level ${level}`;
}

function sizeText(filter: HookBindingFilter): string | null {
	const { minSize, maxSize } = filter;
	if (minSize != null && maxSize != null) return `${formatSize(minSize)} to ${formatSize(maxSize)}`;
	if (minSize != null) return `at least ${formatSize(minSize)}`;
	if (maxSize != null) return `at most ${formatSize(maxSize)}`;
	return null;
}

/** Which uploads a binding runs for, e.g. "Inbox; application/pdf; at most 10 MB". */
export function bindingFilterText(filter: HookBindingFilter, folderName: string | null | undefined): string {
	const folder = filter.folderId ? (folderName ?? 'A folder you cannot open') : null;
	const mimeTypes = filter.mimeTypes?.length ? filter.mimeTypes.join(', ') : null;
	const parts = [folder, mimeTypes, sizeText(filter)].filter((part) => part !== null);
	return parts.length ? parts.join('; ') : 'Every upload';
}
