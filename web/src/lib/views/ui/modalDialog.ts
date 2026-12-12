const FOCUSABLE = [
	'a[href]',
	'button:not([disabled])',
	'input:not([disabled]):not([type="hidden"])',
	'select:not([disabled])',
	'textarea:not([disabled])',
	'[tabindex]:not([tabindex="-1"])'
].join(',');

function focusables(root: HTMLElement): HTMLElement[] {
	return [...root.querySelectorAll<HTMLElement>(FOCUSABLE)];
}

/** Moves focus around from the last element to the first and back, so Tab stays in the dialog. */
function wrapTab(root: HTMLElement, event: KeyboardEvent): void {
	const items = focusables(root);
	const first = items[0];
	const last = items.at(-1);
	if (!first || !last) return;
	const active = root.ownerDocument.activeElement;
	if (event.shiftKey && active === first) {
		event.preventDefault();
		last.focus();
	} else if (!event.shiftKey && active === last) {
		event.preventDefault();
		first.focus();
	}
}

/** The control a dialog starts on: the one marked autofocus, as the browser would pick, else the first. */
function initialFocus(root: HTMLElement): HTMLElement {
	return root.querySelector<HTMLElement>('[autofocus]') ?? focusables(root)[0] ?? root;
}

/** Opens a native `<dialog>` as a modal; where showModal is missing (jsdom), just marks it open. */
function openModal(node: HTMLElement): void {
	const dialog = node as HTMLDialogElement;
	if (typeof dialog.showModal === 'function') {
		if (!dialog.open) dialog.showModal();
	} else {
		dialog.setAttribute('open', '');
	}
}

/**
 * Svelte action for a modal `<dialog>` element: opens it as a modal (the browser makes the rest
 * of the page inert), focuses its autofocus control or else its first one, keeps Tab inside it,
 * calls `onClose` on Escape, and gives focus back to what had it before (the button that opened
 * the dialog) when the dialog goes away. The owner closes the dialog by unmounting it.
 */
export function modalDialog(node: HTMLElement, onClose: () => void) {
	let close = onClose;
	const opener = node.ownerDocument.activeElement as HTMLElement | null;
	openModal(node);
	initialFocus(node).focus();

	const keydown = (event: KeyboardEvent) => {
		if (event.key === 'Escape') {
			event.preventDefault();
			close();
		} else if (event.key === 'Tab') {
			wrapTab(node, event);
		}
	};
	// The browser's own Escape handling would close the dialog behind Svelte's back.
	const cancel = (event: Event) => event.preventDefault();
	node.addEventListener('keydown', keydown);
	node.addEventListener('cancel', cancel);

	return {
		update(next: () => void) {
			close = next;
		},
		destroy() {
			node.removeEventListener('keydown', keydown);
			node.removeEventListener('cancel', cancel);
			opener?.focus?.();
		}
	};
}
