import type { ApiFetch } from '../http/apiFetch';
import { notWired } from '../notWired';
import type { CommentsApi } from './CommentsApi';

/** CommentsApi over the REST API. Not mapped yet (W3-WEB-NOTES): every call rejects. */
export function httpCommentsApi(_api: ApiFetch): CommentsApi {
	const fail = notWired('comments');
	return {
		listThreads: fail,
		createComment: fail,
		updateComment: fail,
		deleteComment: fail,
		setResolved: fail
	};
}
