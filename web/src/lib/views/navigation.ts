/** The sidebar entries of the app shell, matched against the current path for the active state. */
export type NavSection = 'drives' | 'trash' | 'shared' | 'settings' | 'webhooks' | 'hooks' | 'usage' | 'retention' | 'ai' | 'sites';

const PREFIXES: Array<[RegExp, NavSection]> = [
	[/^\/drives\/[^/]+\/trash\/?$/, 'trash'],
	[/^\/(drives\/|$)/, 'drives'],
	[/^\/shared-with-me\b/, 'shared'],
	[/^\/settings\/access-keys\b/, 'settings'],
	[/^\/settings\/webhooks\b/, 'webhooks'],
	[/^\/admin\/hooks\b/, 'hooks'],
	[/^\/admin\/usage\b/, 'usage'],
	[/^\/admin\/retention\b/, 'retention'],
	[/^\/admin\/ai\b/, 'ai'],
	[/^\/sites\b/, 'sites']
];

/** The section the path belongs to, or null for pages outside the sidebar. */
export function navSection(path: string): NavSection | null {
	return PREFIXES.find(([pattern]) => pattern.test(path))?.[1] ?? null;
}

/** The initials shown in the user's avatar: the first letters of the first two words. */
export function initials(name: string): string {
	const words = name.trim().split(/\s+/).filter(Boolean);
	return words
		.slice(0, 2)
		.map((word) => [...word][0]!.toUpperCase())
		.join('');
}
