import type { Anchor } from './menuPlacement';
import type { MenuItem } from './MenuList.svelte';

/** An open right-click menu. */
export interface OpenMenu {
	/** The menu's accessible name. */
	label: string;
	items: MenuItem[];
	anchor: Anchor;
	/** What gets the focus back when the menu closes. */
	returnFocus: HTMLElement | null;
}

/** What takes typed text: keys and right-clicks in it stay the browser's. */
export const TEXT_FIELD = 'textarea, select, [contenteditable], input:not([type="checkbox"], [type="radio"], [type="file"])';

function isInside(event: Event, selector: string): boolean {
	return event.target instanceof Element && event.target.closest(selector) !== null;
}

/** Whether the event asks for the menu of the keyboard: the Menu key or Shift+F10. */
function isMenuKey(event: KeyboardEvent): boolean {
	return event.key === 'ContextMenu' || (event.shiftKey && event.key === 'F10');
}

/** The box of the element that has the focus: a keyboard menu opens at it. */
function focusAnchor(event: KeyboardEvent): Anchor {
	return (event.target as Element).getBoundingClientRect();
}

/**
 * Where to open our menu for a right-click or a menu key, or null to leave the event alone. Shift
 * with a right-click and text fields keep the browser's menu. An event we answer is marked as
 * handled, so an area around an item does not open a second menu; one inside an open menu opens none.
 */
export function menuAnchor(event: MouseEvent | KeyboardEvent): Anchor | null {
	if (event.defaultPrevented || isInside(event, TEXT_FIELD)) return null;
	const fromKeyboard = event instanceof KeyboardEvent;
	if (fromKeyboard ? !isMenuKey(event) : event.shiftKey) return null;
	event.preventDefault();
	// A menu key pressed in a row's open "More actions" menu.
	if (isInside(event, '[role="menu"]')) return null;
	if (fromKeyboard) return focusAnchor(event);
	return { left: event.clientX, right: event.clientX, top: event.clientY, bottom: event.clientY };
}
