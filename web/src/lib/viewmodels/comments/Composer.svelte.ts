import { insertMention, suggestMentions } from './mentions';

/**
 * A comment being written: its text, the caret, and the users it can mention there. Only the
 * users `readers` returns are suggested (the API's answer for the file); the server checks every
 * mention again when the comment is sent.
 */
export class Composer {
	text = $state('');
	/** Where the caret is in `text`; the view reports it on input and on caret moves. */
	caret = $state(0);
	readonly #readers: () => readonly string[];

	constructor(readers: () => readonly string[]) {
		this.#readers = readers;
	}

	/** The readers matching the `@` mention being typed at the caret. */
	get suggestions(): string[] {
		return suggestMentions(this.#readers(), this.text, this.caret);
	}

	get empty(): boolean {
		return this.text.trim() === '';
	}

	/** Completes the mention being typed with `user`. */
	pick(user: string): void {
		const next = insertMention(this.text, this.caret, user);
		this.text = next.text;
		this.caret = next.caret;
	}

	set(text: string): void {
		this.text = text;
		this.caret = text.length;
	}

	clear(): void {
		this.set('');
	}
}
