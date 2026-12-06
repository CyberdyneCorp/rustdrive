import type { Webhook, WebhookAttemptStatus, WebhookDelivery } from '$lib/models/webhooks/types';
import { formatDate } from '../drive/driveFormat';

/** The status column: active, or disabled and why. */
export function statusText(webhook: Webhook): string {
	if (webhook.status === 'active') return 'Active';
	return webhook.disabledReason === 'delivery_failures' ? 'Disabled after 24 hours of failed deliveries' : 'Disabled by its owner';
}

/** "Failing since …" while every recent delivery failed, else null. */
export function failingText(webhook: Webhook): string | null {
	return webhook.failingSince ? `Failing since ${formatDate(webhook.failingSince)}` : null;
}

function count(n: number, one: string, many: string): string {
	return `${n} ${n === 1 ? one : many}`;
}

/** What the subscription receives, e.g. "file.created; 2 folders; application/pdf". */
export function filterText(webhook: Webhook, folderNames: Readonly<Record<string, string | null>>): string {
	const { driveIds = [], folderIds = [], kinds = [], mimeTypes = [] } = webhook.filter;
	const parts = [
		kinds.length ? kinds.join(', ') : 'All events',
		driveIds.length ? count(driveIds.length, 'drive', 'drives') : null,
		folderIds.length === 1 ? (folderNames[folderIds[0]!] ?? 'One folder') : null,
		folderIds.length > 1 ? count(folderIds.length, 'folder', 'folders') : null,
		mimeTypes.length ? mimeTypes.join(', ') : null
	];
	return parts.filter((part) => part !== null).join('; ');
}

export const ATTEMPT_STATUS_LABELS: Record<WebhookAttemptStatus, string> = {
	succeeded: 'Delivered',
	failed: 'Failed',
	skipped_unauthorized: 'Skipped: the owner can no longer read it',
	blocked_egress: 'Blocked: the target is not reachable from Rustdrive'
};

/** The outcome column of the delivery log: status, the receiver's code, and the failure class. */
export function deliveryResultText(delivery: WebhookDelivery): string {
	const parts = [ATTEMPT_STATUS_LABELS[delivery.status]];
	if (delivery.responseCode != null) parts.push(`HTTP ${delivery.responseCode}`);
	if (delivery.error) parts.push(delivery.error);
	return parts.join(' · ');
}
