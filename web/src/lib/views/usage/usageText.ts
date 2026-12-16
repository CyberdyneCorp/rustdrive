import type { QuotaRefusal, QuotaScope } from '$lib/models/usage/types';
import { refusalFreeBytes } from '$lib/models/usage/types';
import type { UsageFigure, UsageWarning } from '$lib/viewmodels/usage/UsageVM.svelte';
import { formatSize } from '../drive/driveFormat';

/** What a scope is called in a sentence. */
const SUBJECT: Record<QuotaScope, string> = {
	tenant: "The organization's storage",
	user: 'Your storage cap'
};

/** The label of a figure in the usage bar. */
export function figureLabel(scope: QuotaScope): string {
	return scope === 'tenant' ? 'Organization' : 'Your cap';
}

/** "4.0 GB of 10.0 GB" or, without a limit, "4.0 GB used". */
export function figureText(figure: UsageFigure): string {
	if (figure.limitBytes === null) return `${formatSize(figure.usedBytes)} used`;
	return `${formatSize(figure.usedBytes)} of ${formatSize(figure.limitBytes)}`;
}

/** The upload queue's line for a file refused by a storage limit. */
export function refusalText(refusal: QuotaRefusal): string {
	const free = refusalFreeBytes(refusal);
	const room = free === null ? '' : ` ${formatSize(free)} free.`;
	if (refusal.scope === 'user') return `Your storage cap is reached:${room || ' no room for this file.'}`;
	if (refusal.scope === 'tenant') return `The organization's storage is full:${room || ' no room for this file.'}`;
	return 'There is not enough storage for this file.';
}

/** The warning banner's sentence. */
export function warningText(warning: UsageWarning): string {
	const subject = SUBJECT[warning.scope];
	if (warning.permanent) return `${subject} is full. New uploads are refused; deleting files still works.`;
	return `${subject} is at ${warning.band} % or more: ${formatSize(warning.freeBytes)} free.`;
}
