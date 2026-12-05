import type { Schema } from '$lib/api/generated';

/**
 * A label of the tenant catalog (labels spec): `id`, `name` (unique case-insensitively), `color`
 * (`#rrggbb`), `createdBy`, `createdAt`. Nodes carry the same shape (`fields=labels`).
 */
export type Label = Schema<'Label'>;

export interface LabelInput {
	name: string;
	color: string;
}

export type LabelPatch = Partial<LabelInput>;

/** At most 64 letters, digits, `-` and `_`. */
const LABEL_NAME = /^[A-Za-z0-9_-]{1,64}$/;
const LABEL_COLOR = /^#[0-9a-fA-F]{6}$/;

export function isLabelName(value: string): boolean {
	return LABEL_NAME.test(value);
}

export function isLabelColor(value: string): boolean {
	return LABEL_COLOR.test(value);
}

/** Who may change the catalog: admins and members create; only admins rename, recolor, delete. */
export type CatalogRole = 'admin' | 'member' | 'guest';
