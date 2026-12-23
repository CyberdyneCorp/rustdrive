import type { DriveFile, FolderTarget } from '$lib/models/drive/types';

/** What the last move did, one to the trash included: the items that moved, each with the folder it came from. */
export interface MoveReport {
	/** The folder the items went to; null is the trash. */
	target: FolderTarget | null;
	items: Array<{ file: DriveFile; from: string }>;
}

/**
 * The move that can be undone. It is kept apart from DriveOperationsVM so that one log can
 * outlive a screen: opening the target folder to look keeps the message and its Undo.
 */
export class MoveLog {
	last = $state.raw<MoveReport | null>(null);
}
