import type { Anchor } from '../annotations/types';
import { ApiError, type Problem } from '../problem';

export const MAX_COMMENT_CHARS = 10_000;
export const MAX_MENTIONS = 20;

/** `@` and a user id: letters, digits, `.`, `_`, `:` and `-`, at most 255 (D-3.7 C7). */
const MENTION = /@([A-Za-z0-9._:-]{1,255})/g;

/** The distinct user ids mentioned in `body`, in order of first mention. */
export function parseMentions(body: string): string[] {
	return [...new Set([...body.matchAll(MENTION)].map((match) => match[1]!))];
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
	pageToken?: string;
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
