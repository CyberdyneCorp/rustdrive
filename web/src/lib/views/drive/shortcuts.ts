import type { MenuKeys } from '../ui/MenuList.svelte';
import { TEXT_FIELD } from '../ui/contextMenu';
import type { Step } from './itemNavigation';

/** Whether shortcuts are written and pressed with Cmd, as on a Mac. */
export function isMac(): boolean {
	return /mac|iphone|ipad/i.test(navigator.platform);
}

/** Ctrl, or Cmd on a Mac. */
export function hasCommandKey(event: MouseEvent | KeyboardEvent): boolean {
	return isMac() ? event.metaKey : event.ctrlKey;
}

/** The keys the menus show beside their actions. */
export function menuKeys(): Record<'rename' | 'trash', MenuKeys> {
	return {
		rename: { text: 'F2', aria: 'F2' },
		trash: isMac() ? { text: 'Cmd+Backspace', aria: 'Meta+Backspace' } : { text: 'Delete', aria: 'Delete' }
	};
}

/** What a key asks of a list of items (K3, K4). */
export type ItemCommand = { kind: 'step'; step: Step; extend: boolean } | { kind: 'all' | 'clear' | 'rename' | 'trash' };

const STEPS: Record<string, Step> = {
	ArrowUp: 'up',
	ArrowDown: 'down',
	ArrowLeft: 'left',
	ArrowRight: 'right',
	Home: 'first',
	End: 'last'
};
const PLAIN: Record<string, ItemCommand> = {
	Escape: { kind: 'clear' },
	F2: { kind: 'rename' },
	Delete: { kind: 'trash' }
};

function withCommandKey(event: KeyboardEvent): ItemCommand | null {
	if (event.shiftKey) return null;
	if (event.key.toLowerCase() === 'a') return { kind: 'all' };
	return isMac() && event.key === 'Backspace' ? { kind: 'trash' } : null;
}

/** The command of a key press, or null for keys that are none; a modifier too many makes it none. */
export function itemCommand(event: KeyboardEvent): ItemCommand | null {
	const command = hasCommandKey(event);
	const modifiers = [event.ctrlKey, event.metaKey, event.altKey].filter(Boolean).length;
	if (command && modifiers === 1) return withCommandKey(event);
	if (modifiers > 0) return null;
	const step = STEPS[event.key];
	if (step) return { kind: 'step', step, extend: event.shiftKey };
	return event.shiftKey ? null : (PLAIN[event.key] ?? null);
}

/**
 * Whether a key press may act on the items in `area`: the focus is in it or nowhere, and not in a
 * text field, while no menu or dialog is open and nothing handled the key before.
 */
export function isForItems(event: KeyboardEvent, area: HTMLElement | null): boolean {
	const { target } = event;
	if (event.defaultPrevented || event.isComposing || !(target instanceof Element)) return false;
	if (target.closest(TEXT_FIELD) || document.querySelector('dialog[open], [role="menu"]')) return false;
	return target === document.body || !!area?.contains(target);
}
