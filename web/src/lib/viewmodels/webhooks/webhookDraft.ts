import { isTargetUrl, MAX_TARGET_URL_LENGTH, type Webhook, type WebhookFilter } from '$lib/models/webhooks/types';
import type { PickedFolder } from '../accessKeys/RootFolderPickerVM.svelte';
import { listText, MAX_FILTER_ENTRIES, parseList } from '../filters/listText';

/**
 * The create and edit form. `kinds` and `mimeTypes` are comma-separated text; `folders` are
 * picked in the folder picker (a drive's root folder stands for the whole drive). Drive IDs a
 * subscription got through the API are not editable here and are kept as they are.
 */
export interface WebhookDraft {
	targetUrl: string;
	kinds: string;
	mimeTypes: string;
	folders: PickedFolder[];
	driveIds: string[];
}

export const EMPTY_WEBHOOK_DRAFT: Readonly<WebhookDraft> = { targetUrl: '', kinds: '', mimeTypes: '', folders: [], driveIds: [] };

/** The form for editing `webhook`; `folderNames` names its folders where known. */
export function draftFromWebhook(webhook: Webhook, folderNames: Readonly<Record<string, string | null>>): WebhookDraft {
	const { filter } = webhook;
	return {
		targetUrl: webhook.targetUrl,
		kinds: listText(filter.kinds),
		mimeTypes: listText(filter.mimeTypes),
		folders: (filter.folderIds ?? []).map((id) => ({ id, name: folderNames[id] ?? 'A folder you cannot open' })),
		driveIds: [...(filter.driveIds ?? [])]
	};
}

/** Why the draft cannot be sent, or null. */
export function webhookDraftProblem(draft: WebhookDraft): string | null {
	if (!isTargetUrl(draft.targetUrl.trim())) {
		return `The target must be an https URL (or http where the server allows it) without a user name or password, at most ${MAX_TARGET_URL_LENGTH} characters.`;
	}
	const lists = [parseList(draft.kinds), parseList(draft.mimeTypes), draft.folders];
	if (lists.some((list) => list.length > MAX_FILTER_ENTRIES)) return `Each filter takes at most ${MAX_FILTER_ENTRIES} entries.`;
	return null;
}

/** The filter the draft describes; an empty list does not restrict. */
export function filterFromDraft(draft: WebhookDraft): WebhookFilter {
	return {
		driveIds: draft.driveIds,
		folderIds: draft.folders.map((folder) => folder.id),
		kinds: parseList(draft.kinds),
		mimeTypes: parseList(draft.mimeTypes)
	};
}
