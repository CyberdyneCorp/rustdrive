import type { Schema } from '$lib/api/generated';
import { jsonBody, requestEmpty, requestJson, segment, withQuery } from '../drive/request';
import type { DriveFile } from '../drive/types';
import type { ApiFetch } from '../http/apiFetch';
import type { LabelsApi } from './LabelsApi';
import type { Label } from './types';

/** The largest page `GET /v1/labels` serves. */
export const LABEL_PAGE_SIZE = 1000;

/** LabelsApi over the REST API (`docs/api/labels.md`). */
export function httpLabelsApi(api: ApiFetch): LabelsApi {
	const label = (labelId: string) => `/v1/labels/${segment(labelId)}`;
	const onFile = (fileId: string, labelId: string) => `/v1/files/${segment(fileId)}/labels/${segment(labelId)}`;

	return {
		async listLabels() {
			const labels: Label[] = [];
			let pageToken: string | undefined;
			do {
				const path = withQuery('/v1/labels', { pageSize: LABEL_PAGE_SIZE, pageToken });
				const page = await requestJson<Schema<'LabelList'>>(api, path);
				labels.push(...page.labels);
				pageToken = page.nextPageToken ?? undefined;
			} while (pageToken);
			return labels;
		},
		createLabel: (input) => requestJson(api, '/v1/labels', jsonBody('POST', input)),
		updateLabel: (labelId, patch) => requestJson(api, label(labelId), jsonBody('PATCH', patch)),
		deleteLabel: (labelId) => requestEmpty(api, label(labelId), { method: 'DELETE' }),
		async labelsOf(fileId) {
			const path = withQuery(`/v1/files/${segment(fileId)}`, { fields: 'id,labels' });
			const file = await requestJson<Partial<DriveFile>>(api, path);
			return file.labels ?? [];
		},
		attachLabel: (fileId, labelId) => requestEmpty(api, onFile(fileId, labelId), { method: 'PUT' }),
		detachLabel: (fileId, labelId) => requestEmpty(api, onFile(fileId, labelId), { method: 'DELETE' })
	};
}
