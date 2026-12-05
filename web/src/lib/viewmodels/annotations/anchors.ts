import type { Anchor } from '$lib/models/annotations/types';
import type { PreviewKind } from '$lib/models/preview/previewType';

/** How annotations are drawn on a preview: a text selection, a box, or a span of the timeline. */
export type AnnotationTool = 'text' | 'box' | 'time';

const TOOLS: Record<PreviewKind, AnnotationTool> = {
	text: 'text',
	markdown: 'text',
	image: 'box',
	pdf: 'box',
	audio: 'time',
	video: 'time'
};

/** The tool for a preview kind; nothing for a file without a preview. */
export function toolFor(kind: string | null | undefined): AnnotationTool | null {
	return kind && kind in TOOLS ? TOOLS[kind as PreviewKind] : null;
}

/** A point in pixels from the top-left corner of the drawn page or image. */
export interface Point {
	x: number;
	y: number;
}

/** The size in pixels the page or image is drawn at. */
export interface Size {
	width: number;
	height: number;
}

/** A box narrower or shorter than this share of the page is a click, not a box. */
export const MIN_BOX = 0.005;

/** Six decimals: about a tenth of a pixel on a 10,000 pixel page. */
const round = (value: number) => Math.round(value * 1e6) / 1e6;
const clamp = (value: number, max: number) => Math.min(Math.max(value, 0), max);

/** One axis of a box: its start and length in [0, 1], the end never past 1. */
function span(from: number, to: number, size: number): [number, number] {
	const start = round(clamp(Math.min(from, to), size) / size);
	const end = round(clamp(Math.max(from, to), size) / size);
	return [start, Math.min(round(end - start), 1 - start)];
}

/**
 * The box dragged from `from` to `to` on a page drawn at `size`, normalized to the page (the
 * annotation's coordinates do not depend on the zoom or the screen): corners in any order, a drag
 * past an edge stops at it. Null for a click or a page that is not drawn.
 */
export function normalizeBox(from: Point, to: Point, size: Size, page: number): Anchor | null {
	if (size.width <= 0 || size.height <= 0) return null;
	const [x, w] = span(from.x, to.x, size.width);
	const [y, h] = span(from.y, to.y, size.height);
	if (w < MIN_BOX || h < MIN_BOX) return null;
	return { type: 'bbox', page, x, y, w, h };
}

/** Where a time range sits on a timeline of `durationMs`, in percent; null without a duration. */
export function timelineSpan(anchor: Anchor, durationMs: number): { left: number; width: number } | null {
	if (anchor.type !== 'time_range' || !(durationMs > 0)) return null;
	const left = Math.min(anchor.startMs / durationMs, 1) * 100;
	const right = Math.min(anchor.endMs / durationMs, 1) * 100;
	return { left, width: right - left };
}

/** `m:ss`, or `h:mm:ss` from an hour. */
export function formatMs(ms: number): string {
	const seconds = Math.floor(ms / 1000);
	const pad = (value: number) => String(value).padStart(2, '0');
	const [h, m, s] = [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60];
	return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${m}:${pad(s)}`;
}

/** Where an annotation points, for the list next to the preview. */
export function anchorLabel(anchor: Anchor): string {
	switch (anchor.type) {
		case 'text_range':
			return `Characters ${anchor.start}–${anchor.end}`;
		case 'bbox':
			return `Box on page ${anchor.page}`;
		case 'time_range':
			return `${formatMs(anchor.startMs)}–${formatMs(anchor.endMs)}`;
	}
}
