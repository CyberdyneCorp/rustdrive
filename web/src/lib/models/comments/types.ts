import type { Anchor } from '../annotations/types';
import { ApiError, type Problem } from '../problem';

export const MAX_COMMENT_CHARS = 10_000;
export const MAX_MENTIONS = 20;

/** `@` and a run of user-id characters, where the `@` does not follow one of them. */
const MENTION = /(?<![A-Za-z0-9._:-])@([A-Za-z0-9._:-]+)/g;
const MAX_MENTION_CHARS = 255;

/**
 * The distinct user ids mentioned in `body`, in order of first mention: the same rule as the
 * server's `mentions` (D-3.7 C7). A mention is `@` and 1 to 255 of `[A-Za-z0-9._:-]`, where the `@`
 * starts the body or follows another character (so `bob@example.com` mentions nobody). Trailing
 * `.` and `:` end a sentence rather than the id; a longer run is not a mention.
 */
export function parseMentions(body: string): string[] {
	const ids = [...body.matchAll(MENTION)]
		.map((match) => match[1]!.replace(/[.:]+$/, ''))
		.filter((id) => id.length > 0 && id.length <= MAX_MENTION_CHARS);
	return [...new Set(ids)];
}

/** One comment. Bodies are untrusted Markdown: render them with `renderMarkdown` only. */
export interface Comment {
	id: string;
	fileId: string;
	/** The id of the thread's root comment. */
	threadId: string;
	/** Null for a root; replies are one level deep, always to the root. */
	parentId: string | null;
	authorId: string;
	/** Null once deleted: a deleted root with replies stays as a placeholder. */
	body: string | null;
	deleted: boolean;
	anchor: Anchor | null;
	mentions: string[];
	createdAt: string;
	editedAt: string | null;
}

/** A root comment and its replies, oldest reply first. */
export interface CommentThread {
	root: Comment;
	replies: Comment[];
	resolvedAt: string | null;
	resolvedBy: string | null;
}

export interface NewComment {
	body: string;
	/** Reply to this comment's thread. */
	parentId?: string;
	anchor?: Anchor;
}

export interface ThreadFilter {
	resolved?: boolean;
}

/** 422 `invalid_mention`: mentioned users who are not tenant members or cannot read the file. */
export class InvalidMentionError extends ApiError {
	override name = 'InvalidMentionError';
	readonly users: string[];

	constructor(users: string[], problem: Partial<Problem> = {}) {
		super({ status: 422, code: 'invalid_mention', title: 'Some mentioned users cannot read this file.', ...problem });
		this.users = users;
	}
}
