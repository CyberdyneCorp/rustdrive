import type {
	HookBinding,
	HookBindingPatch,
	HookComponent,
	HookRun,
	HookSample,
	HookTestResult,
	NewHookBinding
} from './types';

/**
 * Upload hooks (upload-hooks spec, `/v1/hooks`, `/v1/hook-bindings`). Every call needs
 * `rustdrive:admin` and `drive.admin.hooks` (403 otherwise). Failures reject with ApiError: 400
 * for an invalid name, 404 for an unknown component or binding, 413 for a component over the
 * size limit, 422 `invalid_component` for bytes that are not a supported component and for a
 * rebinding to another name, 503 when no hooks role is reachable.
 */
export interface HooksApi {
	/** Uploads the next version of the component `name`. */
	upload(name: string, wasm: Blob): Promise<HookComponent>;
	/** Every component version, by name then version. */
	components(): Promise<HookComponent[]>;
	component(componentId: string): Promise<HookComponent>;
	/** Runs the component on a sample; nothing is committed. */
	test(componentId: string, sample: HookSample): Promise<HookTestResult>;
	/** The component version's runs, newest first. */
	runs(componentId: string): Promise<HookRun[]>;
	/** Every binding, by trigger, priority, then ID. */
	bindings(): Promise<HookBinding[]>;
	createBinding(input: NewHookBinding): Promise<HookBinding>;
	/** Enable, disable, refilter, reorder, or roll back by rebinding another version. */
	updateBinding(bindingId: string, patch: HookBindingPatch): Promise<HookBinding>;
	removeBinding(bindingId: string): Promise<void>;
}
