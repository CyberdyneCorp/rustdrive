import { getContext, hasContext, setContext, type Snippet } from 'svelte';

const KEY = Symbol('shell-slots');

export type SlotName = 'search' | 'folders';

/**
 * Places in the app shell that a page can fill while it is shown: the top bar's search field
 * and the sidebar's folder tree. A page outside the shell (unit tests, public pages) finds no
 * slots and renders those parts inline.
 */
export class ShellSlots {
	search = $state<Snippet | null>(null);
	folders = $state<Snippet | null>(null);

	/** Shows `content` in the slot; the returned function empties it again (an effect's cleanup). */
	fill(name: SlotName, content: Snippet | null): () => void {
		this[name] = content;
		return () => {
			if (this[name] === content) this[name] = null;
		};
	}
}

/** Called by the shell: makes the slots available to the pages it renders. */
export function provideShellSlots(): ShellSlots {
	return setContext(KEY, new ShellSlots());
}

/** The shell's slots, or null when the component is not inside the shell. */
export function shellSlots(): ShellSlots | null {
	return hasContext(KEY) ? getContext<ShellSlots>(KEY) : null;
}
