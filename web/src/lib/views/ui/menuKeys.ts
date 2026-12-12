/** What a key does inside an open menu: move focus to an item, or close the menu. */
export type MenuKeyAction = { kind: 'focus'; index: number } | { kind: 'close'; restoreFocus: boolean };

/**
 * The menu keyboard pattern of WAI-ARIA: arrows wrap around, Home and End jump, Escape closes and
 * gives focus back to the button, Tab closes and lets focus move on. Other keys do nothing.
 */
export function menuKeyAction(key: string, current: number, count: number): MenuKeyAction | null {
	switch (key) {
		case 'ArrowDown':
			return { kind: 'focus', index: (current + 1) % count };
		case 'ArrowUp':
			return { kind: 'focus', index: current <= 0 ? count - 1 : current - 1 };
		case 'Home':
			return { kind: 'focus', index: 0 };
		case 'End':
			return { kind: 'focus', index: count - 1 };
		case 'Escape':
			return { kind: 'close', restoreFocus: true };
		case 'Tab':
			return { kind: 'close', restoreFocus: false };
		default:
			return null;
	}
}
