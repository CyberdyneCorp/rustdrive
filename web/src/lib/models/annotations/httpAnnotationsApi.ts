import type { Schema } from '$lib/api/generated';
import { jsonBody, requestEmpty, requestJson, segment, withQuery } from '../drive/request';
import { pageOf } from '../drive/types';
import type { ApiFetch } from '../http/apiFetch';
import type { AnnotationsApi } from './AnnotationsApi';
import { anchorFromWire, anchorToWire, resolutionFromWire } from './httpAnchor';
import type { Annotation, AnnotationBody } from './types';

type WireAnnotation = Schema<'Annotation'>;

/** The app's annotation: `author` is `authorId`, `editedAt` is `updatedAt`, `resolution` is flattened. */
export function annotationFromWire(wire: WireAnnotation): Annotation {
	return {
		id: wire.id,
		fileId: wire.fileId,
		versionId: wire.versionId,
		onCurrentVersion: wire.onCurrentVersion,
		anchor: anchorFromWire(wire.anchor),
		body: wire.body as AnnotationBody,
		authorId: wire.author,
		createdAt: wire.createdAt,
		updatedAt: wire.editedAt ?? null,
		...resolutionFromWire(wire.resolution)
	};
}

/** AnnotationsApi over `/v1/files/{fileId}/annotations`. Failures reject with ApiError. */
export function httpAnnotationsApi(api: ApiFetch): AnnotationsApi {
	const annotations = (fileId: string) => `/v1/files/${segment(fileId)}/annotations`;
	const annotation = (fileId: string, id: string) => `${annotations(fileId)}/${segment(id)}`;
	const patch = async (fileId: string, id: string, body: { body?: AnnotationBody; resolved?: boolean }) =>
		annotationFromWire(await requestJson<WireAnnotation>(api, annotation(fileId, id), jsonBody('PATCH', body)));

	return {
		async listAnnotations(fileId, filter = {}, pageToken) {
			const path = withQuery(annotations(fileId), { versionId: filter.versionId, resolved: filter.resolved, pageToken });
			const list = await requestJson<Schema<'AnnotationList'>>(api, path);
			return pageOf(list.annotations.map(annotationFromWire), list.nextPageToken);
		},
		async createAnnotation(fileId, anchor, body) {
			const request = { anchor: anchorToWire(anchor), body };
			return annotationFromWire(await requestJson<WireAnnotation>(api, annotations(fileId), jsonBody('POST', request)));
		},
		updateAnnotation: (fileId, annotationId, body) => patch(fileId, annotationId, { body }),
		setResolved: (fileId, annotationId, resolved) => patch(fileId, annotationId, { resolved }),
		deleteAnnotation: (fileId, annotationId) => requestEmpty(api, annotation(fileId, annotationId), { method: 'DELETE' })
	};
}
