import type { AnnotationsApi } from '$lib/models/annotations/AnnotationsApi';
import { anchorError, type Anchor, type Annotation } from '$lib/models/annotations/types';
import type { ChangeBatch, ChangeSource } from '$lib/models/changes/ChangeFeed';
import { isJsonObject } from '$lib/models/json';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { anchorLabel, normalizeBox, type Point, type Size } from './anchors';

/** Pages of annotations loaded per file; a file with more shows the first ones. */
export const MAX_ANNOTATION_PAGES = 20;

/** A new version turns `onCurrentVersion` off for the annotations made before it. */
const NEW_VERSION = 'version.created';

export interface AnnotationLayerDeps {
	annotations: AnnotationsApi;
	/** The signed-in user's subject: their own annotations can be edited. */
	me: string | null;
	timers?: Timers;
}

/** One annotation as the layer shows it. */
export interface AnnotationItem {
	annotation: Annotation;
	/** Made on a version that is no longer the current one: its place may not match. */
	older: boolean;
	resolved: boolean;
	mine: boolean;
	text: string;
	label: string;
}

/** A box being dragged, in pixels of the page drawn at `size`. */
interface Drag {
	from: Point;
	to: Point;
	size: Size;
	page: number;
}

function noteText(annotation: Annotation): string {
	const text = isJsonObject(annotation.body) ? annotation.body.text : undefined;
	return typeof text === 'string' ? text : '';
}

/**
 * The annotations drawn over a file's preview (annotations spec): text ranges on text and
 * Markdown, boxes on images and PDF pages, time ranges on audio and video. Boxes are stored
 * normalized to the page, so they land on the same place at any size. Annotations made on an
 * older version are kept and marked `older`. A text range counts characters (Unicode code points,
 * D-3.7 C17) of the text shown: a text file's content, or a Markdown file's rendered text.
 *
 * Drawing makes a `draft` anchor; `save` stores it with the `note` as `{ "text": note }` on the
 * file's current version. The server decides who may annotate, edit, resolve and delete (403s
 * reach the error panel). Followed changes reload the list on `annotation.*` events, a new
 * version (which turns `onCurrentVersion` off) and a resync.
 */
export class AnnotationLayerVM {
	fileId = $state<string | null>(null);
	annotations = $state<Annotation[]>([]);
	/** Also show (and draw) resolved annotations. */
	showResolved = $state(false);
	/** The annotation picked in the list or on the preview. */
	selectedId = $state<string | null>(null);
	/** The anchor drawn and not saved yet. */
	draft = $state<Anchor | null>(null);
	note = $state('');
	drag = $state<Drag | null>(null);
	/** The annotation whose note is being edited. */
	editingId = $state<string | null>(null);
	editText = $state('');
	readonly errors: ErrorPresenterVM;
	readonly #deps: AnnotationLayerDeps;
	/** Counts opens, so a superseded load drops its result. */
	#generation = 0;
	/** The draft is a time range whose start is marked and whose end is not. */
	#markingEnd = $state(false);

	constructor(deps: AnnotationLayerDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	/** The annotations shown: open ones, and resolved ones too with `showResolved`. */
	get items(): AnnotationItem[] {
		return this.annotations.map((a) => this.#item(a)).filter((item) => this.showResolved || !item.resolved);
	}

	/** The boxes shown on `page` (images are page 1). */
	boxesOn(page: number): AnnotationItem[] {
		return this.items.filter(({ annotation: { anchor } }) => anchor.type === 'bbox' && anchor.page === page);
	}

	get textRanges(): AnnotationItem[] {
		return this.items.filter((item) => item.annotation.anchor.type === 'text_range');
	}

	get timeRanges(): AnnotationItem[] {
		return this.items.filter((item) => item.annotation.anchor.type === 'time_range');
	}

	/** The box being dragged, normalized, for drawing it while the pointer moves. */
	get dragBox(): Anchor | null {
		const drag = this.drag;
		return drag ? normalizeBox(drag.from, drag.to, drag.size, drag.page) : null;
	}

	/** A time range's start is marked: the next mark ends it (even at the same instant). */
	get markingEnd(): boolean {
		return this.#markingEnd && this.draft?.type === 'time_range';
	}

	get draftLabel(): string | null {
		return this.draft ? anchorLabel(this.draft) : null;
	}

	async open(fileId: string): Promise<void> {
		const generation = ++this.#generation;
		if (this.fileId !== fileId) this.#clear();
		this.fileId = fileId;
		const loaded = await this.errors.run(() => this.#loadAll(fileId));
		if (loaded && generation === this.#generation) this.annotations = loaded;
	}

	close(): void {
		this.#generation++;
		this.fileId = null;
		this.#clear();
	}

	select(id: string | null): void {
		this.selectedId = id;
	}

	/** Starts dragging a box at `point` on `page`, drawn at `size`. */
	startBox(point: Point, size: Size, page: number): void {
		this.drag = { from: point, to: point, size, page };
	}

	moveBox(point: Point): void {
		if (this.drag) this.drag = { ...this.drag, to: point };
	}

	/** Ends the drag: a box becomes the draft, a click selects nothing and drafts nothing. */
	endBox(): void {
		const box = this.dragBox;
		this.drag = null;
		if (box) this.#startDraft(box);
	}

	/** Characters `start..end` of the shown text were selected. */
	selectText(start: number, end: number): void {
		if (end > start) this.#startDraft({ type: 'text_range', start, end });
	}

	/** Marks `ms` as the start of a time range, or its end once a start is marked. */
	markTime(ms: number): void {
		const at = Math.max(0, Math.round(ms));
		const draft = this.draft;
		if (this.markingEnd && draft?.type === 'time_range') {
			const [startMs, endMs] = at < draft.startMs ? [at, draft.startMs] : [draft.startMs, at];
			this.draft = { type: 'time_range', startMs, endMs };
			this.#markingEnd = false;
			return;
		}
		this.#startDraft({ type: 'time_range', startMs: at, endMs: at });
		this.#markingEnd = true;
	}

	cancelDraft(): void {
		this.draft = null;
		this.note = '';
		this.#markingEnd = false;
	}

	/** Stores the draft with the note on the file's current version. */
	async save(): Promise<void> {
		const fileId = this.fileId;
		const anchor = this.draft;
		if (!fileId || !anchor || anchorError(anchor) !== null) return;
		const created = await this.errors.run(() =>
			this.#deps.annotations.createAnnotation(fileId, anchor, { text: this.note.trim() })
		);
		if (!created || fileId !== this.fileId) return;
		// A reload that landed first may already list it.
		const others = this.annotations.filter((a) => a.id !== created.id);
		this.annotations = [...others, created];
		this.cancelDraft();
		this.selectedId = created.id;
	}

	startEdit(item: AnnotationItem): void {
		this.editingId = item.annotation.id;
		this.editText = item.text;
	}

	cancelEdit(): void {
		this.editingId = null;
		this.editText = '';
	}

	async saveEdit(): Promise<void> {
		const id = this.editingId;
		const annotation = this.annotations.find((a) => a.id === id);
		if (!annotation) return;
		const body = { ...annotation.body, text: this.editText.trim() };
		const done = await this.#replace(() => this.#deps.annotations.updateAnnotation(annotation.fileId, annotation.id, body));
		if (done) this.cancelEdit();
	}

	async setResolved(item: AnnotationItem, resolved: boolean): Promise<void> {
		const { fileId, id } = item.annotation;
		await this.#replace(() => this.#deps.annotations.setResolved(fileId, id, resolved));
	}

	async remove(item: AnnotationItem): Promise<void> {
		const { fileId, id } = item.annotation;
		const done = await this.errors.run(async () => {
			await this.#deps.annotations.deleteAnnotation(fileId, id);
			return true;
		});
		if (!done) return;
		this.annotations = this.annotations.filter((a) => a.id !== id);
		if (this.selectedId === id) this.selectedId = null;
	}

	/** Reloads on change-feed batches from `source` until the returned function is called. */
	follow(source: ChangeSource): () => void {
		return source.subscribe((batch) => this.onChanges(batch));
	}

	onChanges(batch: ChangeBatch): void {
		const fileId = this.fileId;
		if (!fileId) return;
		const relevant = batch.changes.some(
			(change) => change.fileId === fileId && (change.kind.startsWith('annotation.') || change.kind === NEW_VERSION)
		);
		if (batch.resync || relevant) void this.open(fileId);
	}

	#item(annotation: Annotation): AnnotationItem {
		return {
			annotation,
			older: !annotation.onCurrentVersion,
			resolved: annotation.resolvedAt !== null,
			mine: annotation.authorId === this.#deps.me,
			text: noteText(annotation),
			label: anchorLabel(annotation.anchor)
		};
	}

	#startDraft(anchor: Anchor): void {
		this.draft = anchor;
		this.#markingEnd = false;
		this.selectedId = null;
	}

	async #replace(action: () => Promise<Annotation>): Promise<boolean> {
		const updated = await this.errors.run(action);
		if (!updated) return false;
		this.annotations = this.annotations.map((a) => (a.id === updated.id ? updated : a));
		return true;
	}

	async #loadAll(fileId: string): Promise<Annotation[]> {
		const all: Annotation[] = [];
		let pageToken: string | undefined;
		for (let page = 0; page < MAX_ANNOTATION_PAGES; page++) {
			const next = await this.#deps.annotations.listAnnotations(fileId, {}, pageToken);
			all.push(...next.items);
			pageToken = next.nextPageToken;
			if (!pageToken) break;
		}
		return all;
	}

	#clear(): void {
		this.annotations = [];
		this.selectedId = null;
		this.drag = null;
		this.cancelDraft();
		this.cancelEdit();
	}
}
