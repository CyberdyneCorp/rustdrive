/** A label of the tenant catalog (labels spec). Names are unique case-insensitively. */
export interface Label {
	id: string;
	name: string;
	/** `#rrggbb`. */
	color: string;
}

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
