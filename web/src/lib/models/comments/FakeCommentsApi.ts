import { anchorError } from '../annotations/types';
import type { Page } from '../drive/types';
import { allows, fail, forbidden, invalid, notFound, pageOfItems, type FileAccess } from '../fakeRules';
import type { CommentsApi } from './CommentsApi';
import {
	InvalidMentionError,
	MAX_COMMENT_CHARS,
	MAX_MENTIONS,
	parseMentions,
	type Comment,
	type CommentThread,
	type NewComment,
	type ThreadFilter
} from './types';

const AT = '2026-12-05T10:00:00Z';

interface Resolution {
	resolvedAt: string | null;
	resolvedBy: string | null;
}

/**
 * In-memory comment threads with the server's rules: `comment` to post and resolve, author-only
 * edits, author-or-manager deletes (403), body length and mention count (400), unknown files and
 * comments (404), anchors (422) and mentions of users outside `readers` (InvalidMentionError).
 * A reply to a reply goes to the root; deleting a root with replies leaves a placeholder.
 */
export class FakeCommentsApi implements CommentsApi {
	readonly files = new Map<string, FileAccess>();
	/** In creation order. */
	readonly comments = new Map<string, Comment>();
	readonly resolutions = new Map<string, Resolution>();
	/** The users who can read the files (tenant members with `read`); others cannot be mentioned. */
	readonly readers = new Set<string>(['ada', 'grace', 'linus']);
	me = 'ada';
	pageSize = 50;
	#next = 1;

	addFile(fileId: string, access: FileAccess = 'manage'): void {
		this.files.set(fileId, access);
	}

	async listThreads(fileId: string, filter: ThreadFilter = {}, pageToken?: string): Promise<Page<CommentThread>> {
		this.#access(fileId);
		const roots = [...this.comments.values()].filter((c) => c.fileId === fileId && c.parentId === null).reverse();
		const threads = roots.map((root) => this.#thread(root)).filter((t) => matches(t, filter.resolved));
		return pageOfItems(threads, this.pageSize, pageToken);
	}

	async createComment(fileId: string, input: NewComment): Promise<Comment> {
		this.#require(fileId, 'comment');
		const mentions = this.#checkBody(input.body);
		const anchorProblem = input.anchor ? anchorError(input.anchor) : null;
		if (anchorProblem) fail(422, 'invalid_anchor', anchorProblem);
		const id = `comment-${this.#next++}`;
		const threadId = input.parentId ? this.#comment(fileId, input.parentId).threadId : id;
		const comment: Comment = {
			id,
			fileId,
			threadId,
			parentId: threadId === id ? null : threadId,
			authorId: this.me,
			body: input.body,
			deleted: false,
			anchor: input.anchor ?? null,
			mentions,
			createdAt: AT,
			editedAt: null
		};
		this.comments.set(id, comment);
		return comment;
	}

	async updateComment(fileId: string, commentId: string, body: string): Promise<Comment> {
		const comment = this.#comment(fileId, commentId);
		if (comment.authorId !== this.me || comment.deleted) forbidden();
		const updated = { ...comment, body, mentions: this.#checkBody(body), editedAt: AT };
		this.comments.set(commentId, updated);
		return updated;
	}

	async deleteComment(fileId: string, commentId: string): Promise<void> {
		const comment = this.#comment(fileId, commentId);
		if (comment.authorId !== this.me && !allows(this.#access(fileId), 'manage')) forbidden();
		if (comment.parentId === null && this.#replies(comment.id).length > 0) {
			this.comments.set(commentId, { ...comment, body: null, deleted: true, mentions: [] });
			return;
		}
		this.comments.delete(commentId);
		this.resolutions.delete(commentId);
	}

	async setResolved(fileId: string, threadId: string, resolved: boolean): Promise<CommentThread> {
		this.#require(fileId, 'comment');
		const root = this.#comment(fileId, threadId);
		if (root.parentId !== null) notFound();
		this.resolutions.set(threadId, { resolvedAt: resolved ? AT : null, resolvedBy: resolved ? this.me : null });
		return this.#thread(root);
	}

	#access(fileId: string): FileAccess {
		return this.files.get(fileId) ?? notFound();
	}

	#require(fileId: string, needed: FileAccess): void {
		if (!allows(this.#access(fileId), needed)) forbidden();
	}

	#comment(fileId: string, commentId: string): Comment {
		this.#access(fileId);
		const comment = this.comments.get(commentId);
		return comment?.fileId === fileId ? comment : notFound();
	}

	/** Checks the body and its mentions; returns the mentioned users. */
	#checkBody(body: string): string[] {
		if (body.trim() === '' || body.length > MAX_COMMENT_CHARS) invalid('The comment must have 1 to 10,000 characters.');
		const mentions = parseMentions(body);
		if (mentions.length > MAX_MENTIONS) invalid('A comment can mention at most 20 users.');
		const outsiders = mentions.filter((user) => !this.readers.has(user));
		if (outsiders.length > 0) throw new InvalidMentionError(outsiders);
		return mentions;
	}

	#replies(threadId: string): Comment[] {
		return [...this.comments.values()].filter((c) => c.parentId === threadId);
	}

	#thread(root: Comment): CommentThread {
		const resolution = this.resolutions.get(root.id) ?? { resolvedAt: null, resolvedBy: null };
		return { root, replies: this.#replies(root.id), ...resolution };
	}
}

function matches(thread: CommentThread, resolved: boolean | undefined): boolean {
	return resolved === undefined || (thread.resolvedAt !== null) === resolved;
}
