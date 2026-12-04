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

/**
 * Svelte action for a modal dialog element: focuses its first control, keeps Tab inside it,
 * calls `onClose` on Escape, and gives focus back to what had it before (the button that opened
 * the dialog) when the dialog goes away.
 */
export function modalDialog(node: HTMLElement, onClose: () => void) {
	let close = onClose;
	const opener = node.ownerDocument.activeElement as HTMLElement | null;
	(focusables(node)[0] ?? node).focus();

	const keydown = (event: KeyboardEvent) => {
		if (event.key === 'Escape') {
			event.preventDefault();
			close();
		} else if (event.key === 'Tab') {
			wrapTab(node, event);
		}
	};
	node.addEventListener('keydown', keydown);

	return {
		update(next: () => void) {
			close = next;
		},
		destroy() {
			node.removeEventListener('keydown', keydown);
			opener?.focus?.();
		}
	};
}
