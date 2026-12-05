import type { Clipboard } from '$lib/viewmodels/share/shareSupport';

/**
 * The browser's clipboard. It exists only in secure contexts; without it copying fails and the
 * link stays selectable in its field.
 */
export function browserClipboard(nav: Navigator = navigator): Clipboard {
	return {
		async writeText(text) {
			if (!nav.clipboard) throw new Error('The clipboard is not available here.');
			await nav.clipboard.writeText(text);
		}
	};
}
