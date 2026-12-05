/** The characters of a user id in a mention (the same set as `parseMentions`). */
const ID_CHAR = /[A-Za-z0-9._:-]/;

/** A whole user id that a mention can spell; others (`auth0|123`) would mention someone else. */
const MENTION_ID = /^[A-Za-z0-9._:-]{1,255}$/;

/** At most this many users are suggested at once. */
export const MAX_SUGGESTIONS = 8;

/** A mention being typed: the `@` at `start` and the id typed after it up to the caret. */
export interface PartialMention {
	start: number;
	prefix: string;
}

/** The mention being typed just before `caret`, or null when the caret is not in one. */
export function mentionAt(text: string, caret: number): PartialMention | null {
	let at = caret;
	while (at > 0 && ID_CHAR.test(text[at - 1]!)) at--;
	if (at === 0 || text[at - 1] !== '@') return null;
	const start = at - 1;
	// `bob@example.com` is not a mention: the `@` must start the text or follow another character.
	if (start > 0 && ID_CHAR.test(text[start - 1]!)) return null;
	return { start, prefix: text.slice(at, caret) };
}

/**
 * The users among `readers` whose id starts with what is typed after the `@`, case ignored. Ids a
 * mention cannot spell are left out: `@auth0|123` would mention `auth0`.
 */
export function suggestMentions(readers: readonly string[], text: string, caret: number): string[] {
	const partial = mentionAt(text, caret);
	if (!partial) return [];
	const prefix = partial.prefix.toLowerCase();
	const matches = (user: string) => MENTION_ID.test(user) && user.toLowerCase().startsWith(prefix);
	return readers.filter(matches).slice(0, MAX_SUGGESTIONS);
}

/**
 * Replaces the mention being typed around `caret` with `@user`, followed by a space unless a space
 * or punctuation already follows; the caret goes after it.
 */
export function insertMention(text: string, caret: number, user: string): { text: string; caret: number } {
	const partial = mentionAt(text, caret);
	if (!partial) return { text, caret };
	const rest = text.slice(caret).replace(/^[A-Za-z0-9._:-]*/, '');
	const mention = /^[\s,;!?)]/.test(rest) ? `@${user}` : `@${user} `;
	return { text: text.slice(0, partial.start) + mention + rest, caret: partial.start + mention.length };
}
