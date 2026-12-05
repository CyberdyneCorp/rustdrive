/**
 * Character offsets in the text shown by `container` (its text content, as for a text file's
 * `<pre>` or the rendered Markdown), to and from DOM ranges. A character is a Unicode code point
 * (D-3.7 C17), as Rust's `chars()` and Python's `len` count, not a UTF-16 unit as the DOM counts:
 * an emoji is one character, not two.
 */

/** The number of code points in `text`. */
function codePoints(text: string): number {
	let count = 0;
	for (const _ of text) count++;
	return count;
}

/** The UTF-16 index of code point `points` of `text`; past the end it is the end. */
function utf16Index(text: string, points: number): number {
	let index = 0;
	let passed = 0;
	for (const char of text) {
		if (passed === points) return index;
		index += char.length;
		passed++;
	}
	return index;
}

/** The offset of the DOM position (`node`, `offset`) from the start of `container`'s text. */
function offsetOf(container: Node, node: Node, offset: number): number {
	const range = container.ownerDocument!.createRange();
	range.setStart(container, 0);
	range.setEnd(node, offset);
	return codePoints(range.toString());
}

/** `start..end` of a selection inside `container`, or null when it is empty or reaches outside. */
export function selectionOffsets(container: Node, range: Range): { start: number; end: number } | null {
	if (range.collapsed || !container.contains(range.startContainer) || !container.contains(range.endContainer)) {
		return null;
	}
	return {
		start: offsetOf(container, range.startContainer, range.startOffset),
		end: offsetOf(container, range.endContainer, range.endOffset)
	};
}

/** The text node and offset where character `at` of `container`'s text is. */
function positionAt(container: Node, at: number): { node: Text; offset: number } | null {
	const walker = container.ownerDocument!.createTreeWalker(container, NodeFilter.SHOW_TEXT);
	let passed = 0;
	let last: Text | null = null;
	for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
		const length = codePoints(node.data);
		if (at <= passed + length) return { node, offset: utf16Index(node.data, at - passed) };
		passed += length;
		last = node;
	}
	return last ? { node: last, offset: last.length } : null;
}

/** The DOM range of characters `start..end` of `container`'s text; past the end it stops there. */
export function rangeOf(container: Node, start: number, end: number): Range | null {
	const from = positionAt(container, start);
	const to = positionAt(container, end);
	if (!from || !to) return null;
	const range = container.ownerDocument!.createRange();
	range.setStart(from.node, from.offset);
	range.setEnd(to.node, to.offset);
	return range;
}
