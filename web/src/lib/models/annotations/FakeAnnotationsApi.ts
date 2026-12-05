import type { Page } from '../drive/types';
import { allows, fail, forbidden, notFound, pageOfItems, type FileAccess } from '../fakeRules';
import type { AnnotationsApi } from './AnnotationsApi';
import { anchorError, type Anchor, type Annotation, type AnnotationBody, type AnnotationFilter } from './types';

const AT = '2026-12-05T10:00:00Z';

interface FakeFile {
	access: FileAccess;
	currentVersionId: string;
}

/**
 * In-memory annotations with the server's rules: `comment` to create and resolve, author-only
 * edits, author-or-manager deletes (403), unknown files and annotations (404), anchor validation
 * (422 `invalid_anchor`). `onCurrentVersion` is computed on read, so `newVersion` turns it off.
 */
export class FakeAnnotationsApi implements AnnotationsApi {
	readonly files = new Map<string, FakeFile>();
	readonly annotations = new Map<string, Annotation>();
	me = 'ada';
	pageSize = 100;
	#next = 1;

	addFile(fileId: string, access: FileAccess = 'manage', currentVersionId = `${fileId}-v1`): void {
		this.files.set(fileId, { access, currentVersionId });
	}

	/** A new version of the file was uploaded: earlier annotations are now on an older version. */
	newVersion(fileId: string, versionId: string): void {
		this.#file(fileId).currentVersionId = versionId;
	}

	async listAnnotations(fileId: string, filter: AnnotationFilter = {}, pageToken?: string): Promise<Page<Annotation>> {
		this.#file(fileId);
		const all = [...this.annotations.values()]
			.filter((a) => a.fileId === fileId && matches(a, filter))
			.map((a) => this.#present(a));
		return pageOfItems(all, this.pageSize, pageToken);
	}

	async createAnnotation(fileId: string, anchor: Anchor, body: AnnotationBody): Promise<Annotation> {
		const file = this.#require(fileId, 'comment');
		const invalid = anchorError(anchor);
		if (invalid) fail(422, 'invalid_anchor', invalid);
		const annotation: Annotation = {
			id: `annotation-${this.#next++}`,
			fileId,
			versionId: file.currentVersionId,
			onCurrentVersion: true,
			anchor,
			body,
			authorId: this.me,
			createdAt: AT,
			updatedAt: null,
			resolvedAt: null,
			resolvedBy: null
		};
		this.annotations.set(annotation.id, annotation);
		return annotation;
	}

	async updateAnnotation(fileId: string, annotationId: string, body: AnnotationBody): Promise<Annotation> {
		const annotation = this.#annotation(fileId, annotationId);
		if (annotation.authorId !== this.me) forbidden();
		return this.#save({ ...annotation, body, updatedAt: AT });
	}

	async setResolved(fileId: string, annotationId: string, resolved: boolean): Promise<Annotation> {
		this.#require(fileId, 'comment');
		const annotation = this.#annotation(fileId, annotationId);
		return this.#save({ ...annotation, resolvedAt: resolved ? AT : null, resolvedBy: resolved ? this.me : null });
	}

	async deleteAnnotation(fileId: string, annotationId: string): Promise<void> {
		const file = this.#file(fileId);
		const annotation = this.#annotation(fileId, annotationId);
		if (annotation.authorId !== this.me && !allows(file.access, 'manage')) forbidden();
		this.annotations.delete(annotationId);
	}

	#file(fileId: string): FakeFile {
		return this.files.get(fileId) ?? notFound();
	}

	#require(fileId: string, needed: FileAccess): FakeFile {
		const file = this.#file(fileId);
		if (!allows(file.access, needed)) forbidden();
		return file;
	}

	#annotation(fileId: string, annotationId: string): Annotation {
		this.#file(fileId);
		const annotation = this.annotations.get(annotationId);
		return annotation?.fileId === fileId ? annotation : notFound();
	}

	#save(annotation: Annotation): Annotation {
		this.annotations.set(annotation.id, annotation);
		return this.#present(annotation);
	}

	#present(annotation: Annotation): Annotation {
		const current = this.#file(annotation.fileId).currentVersionId;
		return { ...annotation, onCurrentVersion: annotation.versionId === current };
	}
}

function matches(annotation: Annotation, filter: AnnotationFilter): boolean {
	if (filter.versionId !== undefined && annotation.versionId !== filter.versionId) return false;
	return filter.resolved === undefined || (annotation.resolvedAt !== null) === filter.resolved;
}
