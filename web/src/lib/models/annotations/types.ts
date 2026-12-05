import type { JsonObject } from '../json';

/**
 * Where an annotation (or an anchored comment) points (annotations spec). A box is normalized to
 * the page or image: `x`, `y`, `w`, `h` in [0, 1], the box inside the unit square.
 */
export type Anchor =
	| { type: 'text_range'; start: number; end: number }
	| { type: 'bbox'; page: number; x: number; y: number; w: number; h: number }
	| { type: 'time_range'; startMs: number; endMs: number };

export type AnchorType = Anchor['type'];

/** The body is JSON the client defines, e.g. `{ "text": "Check this figure" }`. */
export type AnnotationBody = JsonObject;

export interface Annotation {
	id: string;
	fileId: string;
	/** The version the annotation was made on; it outlives that version. */
	versionId: string;
	onCurrentVersion: boolean;
	anchor: Anchor;
	body: AnnotationBody;
	authorId: string;
	createdAt: string;
	updatedAt: string | null;
	resolvedAt: string | null;
	resolvedBy: string | null;
}

export interface AnnotationFilter {
	versionId?: string;
	resolved?: boolean;
}

const isCount = (value: number) => Number.isInteger(value) && value >= 0;
const isUnit = (value: number) => Number.isFinite(value) && value >= 0 && value <= 1;

function boxError(anchor: Extract<Anchor, { type: 'bbox' }>): string | null {
	if (!Number.isInteger(anchor.page) || anchor.page < 1) return 'The page must be 1 or more.';
	const { x, y, w, h } = anchor;
	if (![x, y, w, h].every(isUnit) || x + w > 1 || y + h > 1) return 'The box must lie inside the page.';
	return null;
}

/**
 * Why the API would reject `anchor` with 422 `invalid_anchor`, or null when it is valid: offsets
 * are non-negative integers, an end never comes before its start, a box stays in the unit square.
 */
export function anchorError(anchor: Anchor): string | null {
	switch (anchor.type) {
		case 'text_range':
			return isCount(anchor.start) && isCount(anchor.end) && anchor.end >= anchor.start ? null : 'Invalid text range.';
		case 'time_range':
			return isCount(anchor.startMs) && isCount(anchor.endMs) && anchor.endMs >= anchor.startMs ? null : 'Invalid time range.';
		case 'bbox':
			return boxError(anchor);
		default:
			return 'Unknown anchor type.';
	}
}
