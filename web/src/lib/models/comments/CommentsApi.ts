import type { Page } from '../drive/types';
import type { Comment, CommentThread, NewComment, ThreadFilter } from './types';

/**
 * A file's comment threads (comments spec). Failures reject with ApiError: 400 for a folder or
 * shortcut or a body over 10,000 characters, 403 without `comment`, for a non-author edit or a
 * delete by neither the author nor a manager, 404 for an unreadable file or unknown comment,
 * 422 `invalid_anchor`, and InvalidMentionError (422) naming users who cannot read the file.
 */
export interface CommentsApi {
	/** Threads newest first. */
	listThreads(fileId: string, filter?: ThreadFilter, pageToken?: string): Promise<Page<CommentThread>>;
	/** Starts a thread, or replies when `parentId` is set (a reply to a reply goes to the root). */
	createComment(fileId: string, comment: NewComment): Promise<Comment>;
	/** The author only. */
	updateComment(fileId: string, commentId: string, body: string): Promise<Comment>;
	/** The author or a manager. A root with replies stays as a deleted placeholder. */
	deleteComment(fileId: string, commentId: string): Promise<void>;
	/**
	 * Resolve (`true`) or reopen (`false`) a thread; anyone with `comment`. Resolves to the root
	 * and the resolution; the API answers with the root only, so `replies` may be empty.
	 */
	setResolved(fileId: string, threadId: string, resolved: boolean): Promise<CommentThread>;
}
