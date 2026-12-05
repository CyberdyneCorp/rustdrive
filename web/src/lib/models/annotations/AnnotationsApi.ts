import type { Page } from '../drive/types';
import type { Anchor, Annotation, AnnotationBody, AnnotationFilter } from './types';

/**
 * A file's annotations (annotations spec). Failures reject with ApiError: 400 `invalid_request`
 * for a folder or shortcut, 403 without `comment` (create, resolve), for a non-author edit or a
 * delete by neither the author nor a manager, 404 for an unreadable file or unknown annotation,
 * 422 `invalid_anchor`.
 */
export interface AnnotationsApi {
	/** All annotations by default, across versions; narrowed by `filter`. */
	listAnnotations(fileId: string, filter?: AnnotationFilter, pageToken?: string): Promise<Page<Annotation>>;
	/** Made on the file's current version. */
	createAnnotation(fileId: string, anchor: Anchor, body: AnnotationBody): Promise<Annotation>;
	/** The author only. */
	updateAnnotation(fileId: string, annotationId: string, body: AnnotationBody): Promise<Annotation>;
	/** Resolve (`true`) or reopen (`false`); anyone with `comment`. */
	setResolved(fileId: string, annotationId: string, resolved: boolean): Promise<Annotation>;
	/** The author or a manager. */
	deleteAnnotation(fileId: string, annotationId: string): Promise<void>;
}
