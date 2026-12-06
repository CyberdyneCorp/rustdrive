import type { Schema } from '$lib/api/generated';

/** The permission that lets an admin manage upload hooks (decision C7). */
export const ADMIN_HOOKS = 'drive.admin.hooks';

/** A stored component version. */
export type HookComponent = Schema<'HookComponent'>;
/** What a test run on a sample decided and would write. */
export type HookTestResult = Schema<'HookTestResult'>;
export type HookRunResult = Schema<'HookRunResult'>;
export type HookOutcome = Schema<'HookOutcome'>;
/** One recorded run of a component. */
export type HookRun = Schema<'HookRun'>;

export type HookBinding = Schema<'HookBinding'>;
export type HookBindingFilter = Schema<'HookBindingFilter'>;
export type HookBindingTrigger = Schema<'HookBindingTrigger'>;
/** `POST /v1/hook-bindings`. */
export type NewHookBinding = Schema<'CreateHookBindingRequest'>;
/** `PATCH /v1/hook-bindings/{id}`: a `componentId` must be another version of the same name. */
export type HookBindingPatch = Schema<'UpdateHookBindingRequest'>;

/** A sample file for a test run. */
export interface HookSample {
	name: string;
	mimeType?: string;
	content: Blob;
}

/**
 * Whether the API accepts `name` for a component: a lowercase letter, then lowercase letters,
 * digits or `_`, at most 123 characters (it names the metadata namespace `hook.<name>`).
 */
export function isHookName(name: string): boolean {
	return /^[a-z][a-z0-9_]{0,122}$/.test(name);
}
