import type { DriveFile, FolderTarget } from '$lib/models/drive/types';

/** What the last move did: the items that moved, each with the folder it came from. */
export interface MoveReport {
	target: FolderTarget;
	items: Array<{ file: DriveFile; from: string }>;
}

/**
 * The move that can be undone. It is kept apart from DriveOperationsVM so that one log can
 * outlive a screen: opening the target folder to look keeps the message and its Undo.
 */
export class MoveLog {
	last = $state.raw<MoveReport | null>(null);
}
