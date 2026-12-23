import type { FolderTarget } from '$lib/models/drive/types';
import type { DragTypes, DriveDragVM } from '$lib/viewmodels/drive/DriveDragVM';
import type { FolderNode } from '$lib/viewmodels/drive/DriveFolderTreeVM.svelte';
import { droppedFiles } from '../upload/uploadDrop';

export interface DropTarget {
	drag: DriveDragVM;
	folder: FolderTarget;
	/** The folder's node in the tree: a drag that rests on it opens it. */
	node?: FolderNode;
}

/** The one element that shows it takes the drop (`[data-drop-over]` in app.css). */
let highlighted: HTMLElement | null = null;

function highlight(element: HTMLElement | null): void {
	if (highlighted === element) return;
	highlighted?.removeAttribute('data-drop-over');
	element?.setAttribute('data-drop-over', '');
	highlighted = element;
}

function typesOf(event: DragEvent): DragTypes {
	return event.dataTransfer?.types ?? [];
}

/**
 * Svelte action: lets `folder` take dragged items and desktop files, as far as the view model
 * accepts them. The innermost target that accepts a drag has it; it marks the event as handled,
 * so a target around it leaves it alone. Null turns the element into no target.
 */
export function dropTarget(element: HTMLElement, options: DropTarget | null) {
	let target = options;

	function over(event: DragEvent) {
		if (!target) return;
		if (target.node) target.drag.hover(target.node, typesOf(event));
		if (event.defaultPrevented) return;
		const kind = target.drag.accepts(target.folder, typesOf(event));
		if (!kind) return;
		event.preventDefault();
		event.dataTransfer!.dropEffect = kind === 'items' ? 'move' : 'copy';
		highlight(element);
	}

	function leave(event: DragEvent) {
		if (element.contains(event.relatedTarget as Node | null)) return;
		if (target?.node) target.drag.leave();
		if (highlighted === element) highlight(null);
	}

	function drop(event: DragEvent) {
		if (!target || event.defaultPrevented) return;
		const kind = target.drag.accepts(target.folder, typesOf(event));
		if (!kind) return;
		event.preventDefault();
		highlight(null);
		if (kind === 'items') void target.drag.dropItems(target.folder);
		else void target.drag.dropFiles(target.folder, droppedFiles(event.dataTransfer));
	}

	element.addEventListener('dragover', over);
	element.addEventListener('dragleave', leave);
	element.addEventListener('drop', drop);
	return {
		update(next: DropTarget | null) {
			target = next;
		},
		destroy() {
			if (highlighted === element) highlight(null);
			element.removeEventListener('dragover', over);
			element.removeEventListener('dragleave', leave);
			element.removeEventListener('drop', drop);
		}
	};
}

/**
 * For the window's `dragover` and `drop`: a drag no target took highlights nothing. Files dropped
 * beside a target are ignored, where the browser would leave the app to open them.
 */
export function refuseDrag(event: DragEvent): void {
	if (event.defaultPrevented) return;
	highlight(null);
	if (!typesOf(event).includes('Files')) return;
	event.preventDefault();
	event.dataTransfer!.dropEffect = 'none';
}
