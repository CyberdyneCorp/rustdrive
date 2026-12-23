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

/** A timestamp in the user's locale. */
export function formatDate(iso: string, locale?: string): string {
	const date = new Date(iso);
	return Number.isNaN(date.getTime()) ? '' : date.toLocaleString(locale, { dateStyle: 'medium', timeStyle: 'short' });
}

/** "Moved a.txt to Reports." or "Moved 3 items to Reports." */
export function movedMessage({ items, target }: MoveReport): string {
	const what = items.length === 1 ? items[0]!.file.name : `${items.length} items`;
	return `Moved ${what} to ${target.name}.`;
}
