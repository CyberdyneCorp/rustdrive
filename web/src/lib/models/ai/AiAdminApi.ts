import type { AdminAi, ShownProvider } from './types';

/**
 * The organization's consent to AI processing (`/v1/admin/ai`). Every call needs
 * `rustdrive:admin` and `drive.admin.ai` (403 otherwise). `null` is 404 `ai_off`: the operator
 * has the feature off and there is nothing to show.
 */
export interface AiAdminApi {
	status(): Promise<AdminAi | null>;
	/** Consents to `shown`; 409 `conflict` when the operator changed the provider or its notice since. */
	consent(shown: ShownProvider): Promise<AdminAi | null>;
	/** Ends every insight of the organization. Also works while the operator has the feature off. */
	withdraw(): Promise<AdminAi | null>;
}
