import type { DriveFile } from '$lib/models/drive/types';
import type { MoveReport } from '$lib/viewmodels/drive/MoveLog.svelte';

const UNITS = ['B', 'KB', 'MB', 'GB', 'TB'];

/** A byte count for people: 1 decimal from KB up, binary multiples. */
export function formatSize(bytes: number): string {
	let value = bytes;
	let unit = 0;
	while (value >= 1024 && unit < UNITS.length - 1) {
		value /= 1024;
		unit += 1;
	}
	return unit === 0 ? `${value} B` : `${value.toFixed(1)} ${UNITS[unit]}`;
}

/** The length of a name without its extension: what a rename usually changes. */
export function stemLength({ name, kind }: Pick<DriveFile, 'name' | 'kind'>): number {
	const dot = kind === 'file' ? name.lastIndexOf('.') : -1;
	return dot > 0 ? dot : name.length;
}

/** A timestamp in the user's locale. */
export function formatDate(iso: string, locale?: string): string {
	const date = new Date(iso);
	return Number.isNaN(date.getTime()) ? '' : date.toLocaleString(locale, { dateStyle: 'medium', timeStyle: 'short' });
}

/** "Moved a.txt to Reports.", "Moved 3 items to Reports." or "Moved a.txt to the trash." */
export function movedMessage({ items, target }: MoveReport): string {
	const what = items.length === 1 ? items[0]!.file.name : `${items.length} items`;
	return `Moved ${what} to ${target ? target.name : 'the trash'}.`;
}

/** "1 item", "12 items", or "50+ items" while more can be loaded. */
export function listedCount(count: number, more: boolean): string {
	return count === 1 && !more ? '1 item' : `${count}${more ? '+' : ''} items`;
}
