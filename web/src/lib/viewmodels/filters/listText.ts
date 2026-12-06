/** The longest list a filter field takes (the API's limit). */
export const MAX_FILTER_ENTRIES = 50;

/** The entries of a comma- or space-separated text field, trimmed, without blanks or repeats. */
export function parseList(text: string): string[] {
	const entries = text.split(/[\s,]+/).filter((entry) => entry !== '');
	return [...new Set(entries)];
}

/** A list as the text field shows it. */
export function listText(entries: readonly string[] | null | undefined): string {
	return (entries ?? []).join(', ');
}
