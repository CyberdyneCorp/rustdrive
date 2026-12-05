import type { Schema } from '$lib/api/generated';
import type { Anchor } from './types';

export type WireAnchor = Schema<'Anchor'>;
type WireResolution = Schema<'Resolution'>;

/**
 * The API's anchor: the same three shapes, but a time range's members are `start_ms` and
 * `end_ms` on the wire (the anchor is a tagged Rust enum serialized in snake_case).
 */
export function anchorToWire(anchor: Anchor): WireAnchor {
	if (anchor.type !== 'time_range') return anchor;
	return { type: 'time_range', start_ms: anchor.startMs, end_ms: anchor.endMs };
}

export function anchorFromWire(wire: WireAnchor): Anchor {
	if (wire.type !== 'time_range') return wire;
	return { type: 'time_range', startMs: wire.start_ms, endMs: wire.end_ms };
}

/** An annotation's or a thread's `resolution`, flattened into the app's two fields. */
export function resolutionFromWire(resolution: WireResolution | null | undefined): {
	resolvedAt: string | null;
	resolvedBy: string | null;
} {
	return { resolvedAt: resolution?.resolvedAt ?? null, resolvedBy: resolution?.resolvedBy ?? null };
}
