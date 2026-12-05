import type { ApiFetch } from '../http/apiFetch';
import { notWired } from '../notWired';
import type { LabelsApi } from './LabelsApi';

/** LabelsApi over the REST API. Not mapped yet (W3-WEB-SEARCH): every call rejects. */
export function httpLabelsApi(_api: ApiFetch): LabelsApi {
	const fail = notWired('labels');
	return {
		listLabels: fail,
		createLabel: fail,
		updateLabel: fail,
		deleteLabel: fail,
		labelsOf: fail,
		attachLabel: fail,
		detachLabel: fail
	};
}
