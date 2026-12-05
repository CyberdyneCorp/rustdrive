import type { ApiFetch } from '../http/apiFetch';
import { notWired } from '../notWired';
import type { AnnotationsApi } from './AnnotationsApi';

/** AnnotationsApi over the REST API. Not mapped yet (W3-WEB-NOTES): every call rejects. */
export function httpAnnotationsApi(_api: ApiFetch): AnnotationsApi {
	const fail = notWired('annotations');
	return {
		listAnnotations: fail,
		createAnnotation: fail,
		updateAnnotation: fail,
		setResolved: fail,
		deleteAnnotation: fail
	};
}
