/** Why an attempt made no insights, for people; unknown reasons get the general wording. */
const REASONS: Readonly<Record<string, string>> = {
	unsupported: 'The content is neither text nor a picture that can be read.',
	damaged: 'The file is damaged or incomplete.',
	too_large: 'The file is too large.',
	no_text: 'The file has nothing in it to describe.',
	memory: 'The file is too complex to read safely.',
	crashed: 'The file could not be read.',
	timeout: 'Reading the file took too long.',
	bad_answer: 'The AI gave no usable answer.',
	error: 'Something went wrong while the insights were made.'
};

export function reasonText(reason: string): string {
	return REASONS[reason] ?? 'No insights could be made from this file.';
}
