import type { ChangeBatch, ChangeSource } from '$lib/models/changes/ChangeFeed';
import type { CommentsApi } from '$lib/models/comments/CommentsApi';
import type { MentionReaders } from '$lib/models/comments/httpMentionReaders';
import { InvalidMentionError, type Comment, type CommentThread, type ThreadFilter } from '$lib/models/comments/types';
import { renderMarkdown, type SafeMarkdownHtml } from '$lib/models/preview/markdown';
import { ApiError } from '$lib/models/problem';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { Composer } from './Composer.svelte';

export type ThreadChoice = 'all' | 'open' | 'resolved';

const FILTERS: Record<ThreadChoice, ThreadFilter> = {
	all: {},
	open: { resolved: false },
	resolved: { resolved: true }
};

export interface CommentsDeps {
	comments: CommentsApi;
	/** Who can be mentioned: the users the API says can read the file. */
	readers: MentionReaders;
	/** The signed-in user's subject: their own comments can be edited and deleted. */
	me: string | null;
	renderMarkdown?: (source: string) => SafeMarkdownHtml;
	timers?: Timers;
}

function isNotFound(error: unknown): boolean {
	return error instanceof ApiError && error.status === 404;
}

/**
 * A file's comment threads (comments spec): newest thread first with its replies, start a
 * thread, reply, edit and delete one's own comments, resolve and reopen threads. Mentions are
 * suggested only from the users the API says can read the file; a mention the server refuses
 * (422) keeps the text and names the users in `invalidMentions`.
 *
 * Every change reloads the threads already loaded, so replies land where the server put them.
 * Followed `comment.*` events on the file (another user's reply) and a resync reload them too.
 * Bodies are untrusted Markdown: `html` renders them without raw HTML.
 */
export class CommentsVM {
	fileId = $state<string | null>(null);
	threads = $state<CommentThread[]>([]);
	nextPageToken = $state<string | undefined>(undefined);
	filter = $state<ThreadChoice>('all');
	/** The users mentions are offered from. */
	readers = $state<string[]>([]);
	notFound = $state(false);
	/** The mentioned users the server refused on the last send. */
	invalidMentions = $state<string[]>([]);
	/** The thread being replied to and the comment being edited. */
	replyingTo = $state<string | null>(null);
	editingId = $state<string | null>(null);
	readonly draft: Composer;
	readonly reply: Composer;
	readonly edit: Composer;
	readonly errors: ErrorPresenterVM;
	readonly #deps: CommentsDeps;
	readonly #render: (source: string) => SafeMarkdownHtml;
	/** Pages loaded, so a reload shows as many threads. */
	#pages = 1;
	/** Counts opens and reloads, so only the latest one's threads are kept. */
	#generation = 0;

	constructor(deps: CommentsDeps) {
		this.#deps = deps;
		this.#render = deps.renderMarkdown ?? renderMarkdown;
		this.errors = new ErrorPresenterVM(deps.timers);
		const readers = () => this.readers.filter((user) => user !== deps.me);
		this.draft = new Composer(readers);
		this.reply = new Composer(readers);
		this.edit = new Composer(readers);
	}

	/** Shows the threads of `fileId`. */
	async open(fileId: string): Promise<void> {
		if (this.fileId !== fileId) this.#clear();
		this.fileId = fileId;
		this.#pages = 1;
		await this.#reload();
	}

	/**
	 * Loads who can be mentioned on the open file, which is in `driveId`. Pass the drive of the
	 * loaded file, not one named by the URL, so a stale link never offers another drive's members.
	 */
	async loadReaders(driveId: string): Promise<void> {
		const fileId = this.fileId;
		if (!fileId) return;
		const offered = await this.#deps.readers.readersOf(fileId, driveId).catch(() => [] as string[]);
		if (this.fileId === fileId) this.readers = offered;
	}

	close(): void {
		this.#generation++;
		this.fileId = null;
		this.#clear();
	}

	async setFilter(filter: ThreadChoice): Promise<void> {
		this.filter = filter;
		this.#pages = 1;
		await this.#reload();
	}

	async loadMore(): Promise<void> {
		const fileId = this.fileId;
		const pageToken = this.nextPageToken;
		if (!fileId || !pageToken) return;
		// A reload, a new filter or another file started meanwhile replaces the list: drop the page.
		const generation = this.#generation;
		const page = await this.errors.run(() => this.#deps.comments.listThreads(fileId, FILTERS[this.filter], pageToken));
		if (!page || generation !== this.#generation) return;
		const shown = this.threads.map((thread) => thread.root.id);
		this.threads = [...this.threads, ...page.items.filter((thread) => !shown.includes(thread.root.id))];
		this.nextPageToken = page.nextPageToken;
		this.#pages++;
	}

	canEdit(comment: Comment): boolean {
		return !comment.deleted && comment.authorId === this.#deps.me;
	}

	html(comment: Comment): SafeMarkdownHtml {
		return this.#render(comment.body ?? '');
	}

	/** Starts a thread with the draft. */
	async post(): Promise<void> {
		const fileId = this.fileId;
		if (!fileId || this.draft.empty) return;
		const body = this.draft.text;
		if (await this.#send(() => this.#deps.comments.createComment(fileId, { body }))) this.draft.clear();
	}

	startReply(thread: CommentThread): void {
		this.replyingTo = thread.root.id;
		this.reply.clear();
	}

	cancelReply(): void {
		this.replyingTo = null;
		this.reply.clear();
	}

	async sendReply(): Promise<void> {
		const fileId = this.fileId;
		const parentId = this.replyingTo;
		if (!fileId || !parentId || this.reply.empty) return;
		const body = this.reply.text;
		if (await this.#send(() => this.#deps.comments.createComment(fileId, { body, parentId }))) this.cancelReply();
	}

	startEdit(comment: Comment): void {
		this.editingId = comment.id;
		this.edit.set(comment.body ?? '');
	}

	cancelEdit(): void {
		this.editingId = null;
		this.edit.clear();
	}

	async saveEdit(): Promise<void> {
		const fileId = this.fileId;
		const id = this.editingId;
		if (!fileId || !id || this.edit.empty) return;
		const body = this.edit.text;
		if (await this.#send(() => this.#deps.comments.updateComment(fileId, id, body))) this.cancelEdit();
	}

	async remove(comment: Comment): Promise<void> {
		await this.#send(() => this.#deps.comments.deleteComment(comment.fileId, comment.id));
	}

	async setResolved(thread: CommentThread, resolved: boolean): Promise<void> {
		await this.#send(() => this.#deps.comments.setResolved(thread.root.fileId, thread.root.id, resolved));
	}

	/** Reloads on change-feed batches from `source` until the returned function is called. */
	follow(source: ChangeSource): () => void {
		return source.subscribe((batch) => this.onChanges(batch));
	}

	onChanges(batch: ChangeBatch): void {
		const fileId = this.fileId;
		if (!fileId) return;
		const commented = batch.changes.some((change) => change.fileId === fileId && change.kind.startsWith('comment.'));
		if (batch.resync || commented) void this.#reload();
	}

	/** Runs a change, then reloads; a refused mention is kept to show which users it named. */
	async #send(action: () => Promise<unknown>): Promise<boolean> {
		const done = await this.errors.run(async () => {
			try {
				await action();
			} catch (error) {
				if (error instanceof InvalidMentionError) this.invalidMentions = error.users;
				throw error;
			}
			return true;
		});
		if (!done) return false;
		this.invalidMentions = [];
		await this.#reload();
		return true;
	}

	/** Loads as many pages as were shown, from the first. */
	async #reload(): Promise<void> {
		const fileId = this.fileId;
		if (!fileId) return;
		const generation = ++this.#generation;
		const filter = FILTERS[this.filter];
		await this.errors.run(async () => {
			try {
				const threads: CommentThread[] = [];
				let pageToken: string | undefined;
				let pages = 0;
				do {
					const next = await this.#deps.comments.listThreads(fileId, filter, pageToken);
					threads.push(...next.items);
					pageToken = next.nextPageToken;
				} while (pageToken && ++pages < this.#pages);
				if (generation !== this.#generation) return;
				this.threads = threads;
				this.nextPageToken = pageToken;
				this.notFound = false;
			} catch (error) {
				if (generation !== this.#generation) return;
				if (!isNotFound(error)) throw error;
				this.notFound = true;
				this.threads = [];
			}
		});
	}

	#clear(): void {
		this.threads = [];
		this.nextPageToken = undefined;
		this.readers = [];
		this.notFound = false;
		this.invalidMentions = [];
		this.draft.clear();
		this.cancelReply();
		this.cancelEdit();
	}
}
