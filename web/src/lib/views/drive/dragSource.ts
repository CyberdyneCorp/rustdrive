import type { DriveFile } from '$lib/models/drive/types';
import { ITEMS_TYPE, type DriveDragVM } from '$lib/viewmodels/drive/DriveDragVM';

export interface DragSource {
	drag: DriveDragVM;
	file: DriveFile;
}

/** Controls keep their own mouse handling: they neither drag the item nor select it. */
export const CONTROLS = 'button, input, label, form, [role="menu"]';

/** The picture that follows the pointer. The browser copies it at once, so it is removed again. */
function setPicture(data: DataTransfer, text: string): void {
	const picture = document.createElement('div');
	picture.className = 'drag-picture';
	picture.textContent = text;
	document.body.append(picture);
	data.setDragImage(picture, -12, -4);
	setTimeout(() => picture.remove());
}

/** Svelte action: makes a row or tile draggable. Null makes it an ordinary element. */
export function dragSource(element: HTMLElement, options: DragSource | null) {
	let source = options;
	let fromHandle = true;

	function apply() {
		if (source) element.setAttribute('draggable', 'true');
		else element.removeAttribute('draggable');
	}

	function press(event: PointerEvent) {
		// A long press on a touch screen opens the menu instead.
		fromHandle = event.pointerType !== 'touch' && !(event.target as Element).closest(CONTROLS);
	}

	function start(event: DragEvent) {
		// Selected text inside the row is dragged as text, as anywhere else.
		if (!source || event.target !== element) return;
		const items = fromHandle ? source.drag.start(source.file) : [];
		if (items.length === 0 || !event.dataTransfer) {
			event.preventDefault();
			return;
		}
		event.dataTransfer.setData(ITEMS_TYPE, 'items');
		event.dataTransfer.effectAllowed = 'move';
		setPicture(event.dataTransfer, items.length === 1 ? items[0]!.name : `${items.length} items`);
	}

	const end = () => source?.drag.end();

	apply();
	element.addEventListener('pointerdown', press);
	element.addEventListener('dragstart', start);
	element.addEventListener('dragend', end);
	return {
		update(next: DragSource | null) {
			source = next;
			apply();
		},
		destroy() {
			element.removeEventListener('pointerdown', press);
			element.removeEventListener('dragstart', start);
			element.removeEventListener('dragend', end);
		}
	};
}
