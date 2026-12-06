import type { HookBinding, HookBindingFilter, HookBindingTrigger } from '$lib/models/hooks/types';
import type { PickedFolder } from '../accessKeys/RootFolderPickerVM.svelte';
import { listText, MAX_FILTER_ENTRIES, parseList } from '../filters/listText';

/**
 * The binding form. `mimeTypes` is comma-separated text; a cleared size reads as no bound; no
 * folder means every folder.
 */
export interface BindingDraft {
	componentId: string;
	trigger: HookBindingTrigger;
	priority: number | null;
	enabled: boolean;
	failOpen: boolean;
	folder: PickedFolder | null;
	mimeTypes: string;
	minSize: number | null;
	maxSize: number | null;
}

export function emptyBindingDraft(componentId = ''): BindingDraft {
	return { componentId, trigger: 'pre_commit', priority: 0, enabled: false, failOpen: false, folder: null, mimeTypes: '', minSize: null, maxSize: null };
}

/** The form for editing `binding`; `folderName` names its folder where known. */
export function draftFromBinding(binding: HookBinding, folderName: string | null | undefined): BindingDraft {
	const { filter } = binding;
	return {
		componentId: binding.componentId,
		trigger: binding.trigger,
		priority: binding.priority,
		enabled: binding.enabled,
		failOpen: binding.failOpen,
		folder: filter.folderId ? { id: filter.folderId, name: folderName ?? 'A folder you cannot open' } : null,
		mimeTypes: listText(filter.mimeTypes),
		minSize: filter.minSize ?? null,
		maxSize: filter.maxSize ?? null
	};
}

/** Fail-open only means something for pre-commit hooks: a post-commit binding never blocks. */
export function failOpenApplies(draft: Pick<BindingDraft, 'trigger'>): boolean {
	return draft.trigger === 'pre_commit';
}

/** The `failOpen` to send: false for a trigger it does not apply to. */
export function failOpenFromDraft(draft: Pick<BindingDraft, 'trigger' | 'failOpen'>): boolean {
	return failOpenApplies(draft) && draft.failOpen;
}

/** A number input that was cleared reads as empty (null), not as 0. */
export function numberField(value: number | null | undefined): number | null {
	return value === undefined || value === null || Number.isNaN(value) ? null : value;
}

function isSize(value: number | null): boolean {
	return value === null || (Number.isInteger(value) && value >= 0);
}

/** Why the draft cannot be sent, or null. */
export function bindingDraftProblem(draft: BindingDraft): string | null {
	if (draft.componentId === '') return 'Choose a component version.';
	if (!Number.isInteger(numberField(draft.priority) ?? 0)) return 'Priority must be a whole number.';
	const [min, max] = [numberField(draft.minSize), numberField(draft.maxSize)];
	if (!isSize(min) || !isSize(max)) return 'Sizes must be whole numbers of bytes, 0 or more.';
	if (min !== null && max !== null && min > max) return 'The smallest size cannot be larger than the largest.';
	if (parseList(draft.mimeTypes).length > MAX_FILTER_ENTRIES) return `The filter takes at most ${MAX_FILTER_ENTRIES} MIME types.`;
	return null;
}

/** The filter the draft describes; absent fields do not restrict. */
export function filterFromDraft(draft: BindingDraft): HookBindingFilter {
	return {
		folderId: draft.folder?.id ?? null,
		mimeTypes: parseList(draft.mimeTypes),
		minSize: numberField(draft.minSize),
		maxSize: numberField(draft.maxSize)
	};
}
