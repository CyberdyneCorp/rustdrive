import { fail, forbidden, invalid, notFound } from '../fakeRules';
import type { HooksApi } from './HooksApi';
import {
	isHookName,
	type HookBinding,
	type HookBindingPatch,
	type HookComponent,
	type HookRun,
	type HookSample,
	type HookTestResult,
	type NewHookBinding
} from './types';

/** The first bytes of every WebAssembly binary. */
const WASM_MAGIC = [0x00, 0x61, 0x73, 0x6d];

/** What `test` answers unless a test sets `testResult`. */
const ACCEPTING: HookTestResult = {
	preCommit: { outcome: 'accepted', labels: [], annotations: [], logs: [], fuel: 1, durationMs: 1 },
	postCommit: { outcome: 'completed', labels: [], annotations: [], logs: [], fuel: 1, durationMs: 1 }
};

/**
 * In-memory hooks with the server's rules (decision C19): every call needs `isAdmin` (403), a
 * name must be a hook name (400), bytes without the WebAssembly magic are 422
 * `invalid_component`, each upload under a name is its next version, a binding names an existing
 * component (404) and a rebinding stays within one name (422), unknown IDs are 404.
 */
export class FakeHooksApi implements HooksApi {
	readonly stored: HookComponent[] = [];
	readonly bound: HookBinding[] = [];
	/** Runs by component ID, newest first. */
	readonly runLog = new Map<string, HookRun[]>();
	/** Every test call, as `[componentId, sample name]`. */
	readonly tests: [string, string][] = [];
	/** Whether the caller holds `rustdrive:admin` and `drive.admin.hooks`. */
	isAdmin = true;
	testResult: HookTestResult = ACCEPTING;
	now = () => '2026-12-06T10:00:00Z';
	#next = 1;

	async upload(name: string, wasm: Blob): Promise<HookComponent> {
		this.#admin();
		if (!isHookName(name)) invalid('Invalid hook name.');
		const head = new Uint8Array(await wasm.slice(0, 4).arrayBuffer());
		if (!WASM_MAGIC.every((byte, i) => head[i] === byte)) {
			fail(422, 'invalid_component', 'Not a component of a supported world.');
		}
		const version = this.stored.filter((c) => c.name === name).length + 1;
		const component: HookComponent = {
			id: this.#id(),
			name,
			version,
			sha256: '0'.repeat(64),
			witVersion: '0.1.0',
			size: wasm.size,
			state: 'staged',
			createdBy: 'ada',
			createdAt: this.now()
		};
		this.stored.push(component);
		return component;
	}

	async components(): Promise<HookComponent[]> {
		this.#admin();
		return [...this.stored].sort((a, b) => a.name.localeCompare(b.name) || a.version - b.version);
	}

	async component(componentId: string): Promise<HookComponent> {
		this.#admin();
		return this.#component(componentId);
	}

	async test(componentId: string, sample: HookSample): Promise<HookTestResult> {
		this.#admin();
		this.#component(componentId);
		this.tests.push([componentId, sample.name]);
		return this.testResult;
	}

	async runs(componentId: string): Promise<HookRun[]> {
		this.#admin();
		this.#component(componentId);
		return this.runLog.get(componentId) ?? [];
	}

	async bindings(): Promise<HookBinding[]> {
		this.#admin();
		return [...this.bound].sort((a, b) => a.trigger.localeCompare(b.trigger) || a.priority - b.priority);
	}

	async createBinding(input: NewHookBinding): Promise<HookBinding> {
		this.#admin();
		const component = this.#component(input.componentId);
		const binding: HookBinding = {
			id: this.#id(),
			componentId: component.id,
			trigger: input.trigger,
			filter: input.filter ?? {},
			priority: input.priority ?? 0,
			enabled: input.enabled ?? false,
			failOpen: input.failOpen ?? false,
			createdAt: this.now(),
			updatedAt: this.now()
		};
		this.bound.push(binding);
		component.state = 'bound';
		return binding;
	}

	async updateBinding(bindingId: string, patch: HookBindingPatch): Promise<HookBinding> {
		this.#admin();
		const binding = this.#binding(bindingId);
		if (patch.componentId != null) this.#checkRebinding(binding, patch.componentId);
		const updated: HookBinding = { ...binding, ...definedFields(patch), updatedAt: this.now() };
		this.bound[this.bound.indexOf(binding)] = updated;
		return updated;
	}

	async removeBinding(bindingId: string): Promise<void> {
		this.#admin();
		this.bound.splice(this.bound.indexOf(this.#binding(bindingId)), 1);
	}

	#checkRebinding(binding: HookBinding, componentId: string): void {
		const from = this.#component(binding.componentId);
		const to = this.#component(componentId);
		if (from.name !== to.name) fail(422, 'invalid_request', 'A binding can only move to another version of its component.');
	}

	#admin(): void {
		if (!this.isAdmin) forbidden();
	}

	#component(componentId: string): HookComponent {
		return this.stored.find((c) => c.id === componentId) ?? notFound();
	}

	#binding(bindingId: string): HookBinding {
		return this.bound.find((b) => b.id === bindingId) ?? notFound();
	}

	#id(): string {
		return `00000000-0000-0000-0000-${String(this.#next++).padStart(12, '0')}`;
	}
}

/** The fields of `patch` that are set. */
function definedFields(patch: HookBindingPatch): Partial<HookBinding> {
	return Object.fromEntries(Object.entries(patch).filter(([, value]) => value != null)) as Partial<HookBinding>;
}
