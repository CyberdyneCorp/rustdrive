import type { Label, LabelInput, LabelPatch } from './types';

/**
 * The tenant's label catalog and the labels on nodes (labels spec). Failures reject with
 * ApiError: 400 for an invalid name or color, 403 by role (catalog) or without `write` (node),
 * 404 for an unknown label or unreadable node, 409 `name_conflict` for a duplicate name.
 */
export interface LabelsApi {
	/** Every label of the tenant, by name. */
	listLabels(): Promise<Label[]>;
	createLabel(input: LabelInput): Promise<Label>;
	/** Admins only. */
	updateLabel(labelId: string, patch: LabelPatch): Promise<Label>;
	/** Admins only; detaches the label from every node. */
	deleteLabel(labelId: string): Promise<void>;
	/** The labels on a node (`GET /v1/files/{id}?fields=labels`). */
	labelsOf(fileId: string): Promise<Label[]>;
	/** `PUT /v1/files/{id}/labels/{labelId}`; attaching twice is not an error. */
	attachLabel(fileId: string, labelId: string): Promise<void>;
	/** `DELETE /v1/files/{id}/labels/{labelId}`; detaching one the node lacks is not an error. */
	detachLabel(fileId: string, labelId: string): Promise<void>;
}
