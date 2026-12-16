import { MAX_HOLD_NAME, MAX_HOLD_REASON, MAX_HOLD_TARGETS, type HoldOn, type LegalHold } from '$lib/models/legalHolds/types';

export type HoldOnKind = 'node' | 'drive' | 'user';

/** A target on the form: what is sent, and what the form shows for it. */
export interface DraftTarget {
	on: HoldOn;
	label: string;
}

/** A hold being placed, or (with `hold`) an active hold that gets more targets. */
export interface HoldDraft {
	hold: LegalHold | null;
	name: string;
	reason: string;
	targets: DraftTarget[];
	/** The target being typed. */
	kind: HoldOnKind;
	id: string;
	formError: string | null;
}

/** A hold being lifted: the reason, and its name typed as it is. */
export interface LiftDraft {
	hold: LegalHold;
	reason: string;
	confirmName: string;
	formError: string | null;
}

const UUID = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
const KIND_LABELS: Record<HoldOnKind, string> = { node: 'File or folder', drive: 'Drive', user: 'User' };

export function emptyHoldDraft(hold: LegalHold | null): HoldDraft {
	return { hold, name: '', reason: '', targets: [], kind: 'node', id: '', formError: null };
}

/** Characters as the server counts them: code points, without the space around the text. */
const lengthOf = (text: string) => [...text.trim()].length;
const fits = (text: string, max: number) => lengthOf(text) >= 1 && lengthOf(text) <= max;

export function reasonError(reason: string): string | null {
	return fits(reason, MAX_HOLD_REASON) ? null : `Enter a reason of 1 to ${MAX_HOLD_REASON} characters.`;
}

/** The target typed on the form, or what is wrong with its ID. */
export function typedTarget(kind: HoldOnKind, typed: string): DraftTarget | { error: string } {
	const id = typed.trim();
	const label = `${KIND_LABELS[kind]} ${id}`;
	if (kind === 'user') return id ? { on: { user: id }, label } : { error: 'Enter a user ID.' };
	if (!UUID.test(id)) return { error: `This is not a ${kind === 'drive' ? 'drive' : 'file or folder'} ID.` };
	return { on: kind === 'drive' ? { driveId: id } : { nodeId: id }, label };
}

export function sameTarget(a: HoldOn, b: HoldOn): boolean {
	return JSON.stringify(a).toLowerCase() === JSON.stringify(b).toLowerCase();
}

/** Why the form cannot be sent yet, or null. Adding targets needs no name and no reason. */
export function holdDraftError(draft: HoldDraft): string | null {
	if (!draft.hold && !fits(draft.name, MAX_HOLD_NAME)) return `Enter a name of 1 to ${MAX_HOLD_NAME} characters.`;
	const reason = draft.hold ? null : reasonError(draft.reason);
	if (reason) return reason;
	if (draft.targets.length === 0) return 'Add at least one target.';
	return draft.targets.length > MAX_HOLD_TARGETS ? `A hold has at most ${MAX_HOLD_TARGETS} targets.` : null;
}
