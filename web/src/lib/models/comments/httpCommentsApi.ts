import type { Schema } from '$lib/api/generated';
import { anchorFromWire, anchorToWire, resolutionFromWire } from '../annotations/httpAnchor';
import { jsonBody, requestEmpty, requestJson, segment, withQuery } from '../drive/request';
import { pageOf } from '../drive/types';
import type { ApiFetch } from '../http/apiFetch';
import { ApiError } from '../problem';
import type { CommentsApi } from './CommentsApi';
import { InvalidMentionError, type Comment, type CommentThread } from './types';

type WireComment = Schema<'Comment'>;

/** The app's comment: `author` is `authorId`, a set `deletedAt` is `deleted`, absent values are null. */
export function commentFromWire(wire: WireComment): Comment {
	return {
		id: wire.id,
		fileId: wire.fileId,
		threadId: wire.threadId,
		parentId: wire.parentId ?? null,
		authorId: wire.author,
		body: wire.body ?? null,
		deleted: Boolean(wire.deletedAt),
		anchor: wire.anchor ? anchorFromWire(wire.anchor) : null,
		mentions: wire.mentions,
		createdAt: wire.createdAt,
		editedAt: wire.editedAt ?? null
	};
}

/** A thread: the root carries the thread's resolution. */
export function threadFromWire(root: WireComment, replies: WireComment[]): CommentThread {
	return { root: commentFromWire(root), replies: replies.map(commentFromWire), ...resolutionFromWire(root.resolution) };
}

/** A 422 `invalid_mention` becomes InvalidMentionError naming the users; anything else is rethrown. */
async function mentioning<T>(request: () => Promise<T>): Promise<T> {
	try {
		return await request();
	} catch (error) {
		if (error instanceof ApiError && error.problem.code === 'invalid_mention') {
			throw new InvalidMentionError(error.problem.users ?? [], error.problem);
		}
		throw error;
	}
}

/** CommentsApi over `/v1/files/{fileId}/comments`. Failures reject with ApiError. */
export function httpCommentsApi(api: ApiFetch): CommentsApi {
	const comments = (fileId: string) => `/v1/files/${segment(fileId)}/comments`;
	const comment = (fileId: string, id: string) => `${comments(fileId)}/${segment(id)}`;
	const patch = (fileId: string, id: string, body: Schema<'UpdateCommentRequest'>) =>
		requestJson<WireComment>(api, comment(fileId, id), jsonBody('PATCH', body));

	return {
		async listThreads(fileId, filter = {}, pageToken) {
			const path = withQuery(comments(fileId), { resolved: filter.resolved, pageToken });
			const list = await requestJson<Schema<'CommentThreadList'>>(api, path);
			return pageOf(
				list.threads.map((thread) => threadFromWire(thread.root, thread.replies)),
				list.nextPageToken
			);
		},
		createComment(fileId, input) {
			const request: Schema<'CreateCommentRequest'> = {
				body: input.body,
				parentId: input.parentId,
				anchor: input.anchor ? anchorToWire(input.anchor) : undefined
			};
			return mentioning(async () =>
				commentFromWire(await requestJson<WireComment>(api, comments(fileId), jsonBody('POST', request)))
			);
		},
		updateComment(fileId, commentId, body) {
			return mentioning(async () => commentFromWire(await patch(fileId, commentId, { body })));
		},
		deleteComment: (fileId, commentId) => requestEmpty(api, comment(fileId, commentId), { method: 'DELETE' }),
		// The API answers with the root only, so the thread comes back without its replies.
		setResolved: async (fileId, threadId, resolved) => threadFromWire(await patch(fileId, threadId, { resolved }), [])
	};
}
