import type { Schema } from '$lib/api/generated';

/** The permission that lets an admin consent to AI processing for the organization, or withdraw it. */
export const ADMIN_AI = 'drive.admin.ai';

/** What a model wrote about a file. Untrusted: a file can make a model write anything, so it is shown as text only. */
export type Insights = Schema<'Insights'>;
/** `making`: a job is queued or runs. `waiting`: the provider did not answer, and is asked again later. */
export type InsightsProgress = Schema<'InsightsProgress'>;

/** One answer of the insights route (docs/api/insights.md, "Reading and asking"). */
export type InsightsAnswer =
	| { kind: 'ready'; insights: Insights }
	| { kind: 'pending'; state: InsightsProgress; retryAfterSeconds: number }
	/** None: nobody asked (no `reason`), or an attempt made none. */
	| { kind: 'none'; reason: string | null; retryAfterSeconds: number }
	/** The operator or the organization has the feature off. */
	| { kind: 'off' };

/** Reasons that are the file's own: asking again changes nothing before a newer release. */
const FINAL_REASONS = new Set(['unsupported', 'damaged', 'too_large', 'no_text', 'memory', 'crashed']);

export function isFinalReason(reason: string | null): boolean {
	return reason !== null && FINAL_REASONS.has(reason);
}

export type AdminAi = Schema<'AdminAi'>;
export type AiConsentState = Schema<'AiConsentState'>;
export type AiProviderNotice = Schema<'AiProviderNotice'>;
/** What a consent sends back: the provider and the notice as the admin was shown them. */
export type ShownProvider = Pick<AiProviderNotice, 'id' | 'noticeSha256'>;
