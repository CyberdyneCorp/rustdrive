import type { AiConsentState } from '$lib/models/ai/types';

type Tone = 'neutral' | 'success' | 'warning';

/** Where the consent stands, for people. */
export const CONSENT_STATE: Record<AiConsentState, { badge: string; tone: Tone; text: string }> = {
	none: { badge: 'Not allowed', tone: 'neutral', text: 'Nobody has allowed AI processing. No file is sent.' },
	in_force: {
		badge: 'Allowed',
		tone: 'success',
		text: 'People with write access to a file can have it described. Nothing is sent on its own.'
	},
	lapsed: {
		badge: 'Lapsed',
		tone: 'warning',
		text: 'The operator changed the provider or its notice after the consent. No file is sent and insights are hidden until somebody consents again. After 30 days they are deleted.'
	},
	withdrawn: { badge: 'Withdrawn', tone: 'neutral', text: 'The consent was withdrawn. No file is sent, and the insights are being deleted.' }
};
