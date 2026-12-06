import type { HooksApi } from '$lib/models/hooks/HooksApi';
import { ADMIN_HOOKS, isHookName, type HookBinding, type HookComponent, type HookRun, type HookTestResult } from '$lib/models/hooks/types';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import type { PickerDriveApi } from '../accessKeys/RootFolderPickerVM.svelte';
import { emptyBindingDraft, filterFromDraft, numberField } from './bindingDraft';
import { BindingFormVM } from './BindingFormVM.svelte';
import { HookBindingVM } from './HookBindingVM.svelte';

export interface HooksAdminDeps {
	api: HooksApi;
	/** The caller's product permissions (`GET /v1/me`). */
	permissions: () => Promise<readonly string[]>;
	/** Names the filter folders of bindings, and feeds the folder picker. */
	files: PickerDriveApi;
	timers?: Timers;
}

/**
 * Admin → Upload hooks: upload a component version, test it on a sample file (verdict, would-be
 * metadata, labels, logs, fuel, duration; nothing is committed), see its runs, and bind it (each
 * binding a `HookBindingVM`).
 *
 * The screen asks for the caller's permissions first and calls the hooks API only when they
 * include `drive.admin.hooks`: without it the screen is "not authorized", and when the
 * permissions cannot be loaded it shows the error and makes no hook call either.
 */
export class HooksAdminVM {
	/** null until the permissions are known. */
	authorized = $state<boolean | null>(null);
	loaded = $state(false);
	components = $state<HookComponent[]>([]);
	bindings = $state<HookBindingVM[]>([]);
	uploadName = $state('');
	uploadFile = $state<File | null>(null);
	uploadError = $state<string | null>(null);
	/** The component version whose test panel and runs are shown. */
	selected = $state<HookComponent | null>(null);
	sample = $state<File | null>(null);
	testResult = $state<HookTestResult | null>(null);
	runs = $state<HookRun[]>([]);
	/** The "new binding" form while it is open. */
	newBinding = $state<BindingFormVM | null>(null);
	/** Filter folder names by ID; null when the folder can no longer be opened. */
	folderNames = $state<Record<string, string | null>>({});
	readonly errors: ErrorPresenterVM;
	readonly #deps: HooksAdminDeps;

	constructor(deps: HooksAdminDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	/** Checks the permission, then loads components and bindings; a retry re-runs both. */
	async open(): Promise<void> {
		await this.errors.run(async () => {
			const permissions = await this.#deps.permissions();
			this.authorized = permissions.includes(ADMIN_HOOKS);
			if (this.authorized) await this.#load();
		});
	}

	/** Loads components and bindings again; the selected version stays selected if it still exists. */
	async reload(): Promise<void> {
		if (this.authorized) await this.errors.run(() => this.#load());
	}

	async #load(): Promise<void> {
		const [components, bindings] = await Promise.all([this.#deps.api.components(), this.#deps.api.bindings()]);
		this.components = components;
		this.bindings = bindings.map((binding) => this.#row(binding, components));
		this.selected = components.find((c) => c.id === this.selected?.id) ?? null;
		this.loaded = true;
		await this.#nameFolders();
	}

	/** Uploads `uploadFile` as the next version of `uploadName` and selects it for a test. */
	async upload(): Promise<boolean> {
		const name = this.uploadName.trim();
		const file = this.uploadFile;
		this.uploadError = uploadProblem(name, file);
		if (this.uploadError || !file) return false;
		const component = await this.errors.run(() => this.#deps.api.upload(name, file));
		if (!component) return false;
		this.uploadName = '';
		this.uploadFile = null;
		await this.reload();
		await this.select(this.components.find((c) => c.id === component.id) ?? component);
		return true;
	}

	/** Shows the test panel and runs of `component`. */
	async select(component: HookComponent): Promise<void> {
		this.selected = component;
		this.sample = null;
		this.testResult = null;
		this.runs = [];
		await this.loadRuns();
	}

	closeSelected(): void {
		this.selected = null;
		this.testResult = null;
		this.runs = [];
	}

	async loadRuns(): Promise<void> {
		const component = this.selected;
		if (!component) return;
		const runs = await this.errors.run(() => this.#deps.api.runs(component.id));
		if (runs && this.selected?.id === component.id) this.runs = runs;
	}

	/** Runs the selected version on `sample`; the test writes only its run record. */
	async test(): Promise<boolean> {
		const component = this.selected;
		const sample = this.sample;
		if (!component || !sample) return false;
		this.testResult = null;
		const result = await this.errors.run(() =>
			this.#deps.api.test(component.id, { name: sample.name, mimeType: sample.type || undefined, content: sample })
		);
		if (!result || this.selected?.id !== component.id) return false;
		this.testResult = result;
		await this.loadRuns();
		return true;
	}

	/** Opens the "new binding" form, preset to the selected version. */
	openNewBinding(): void {
		this.newBinding = new BindingFormVM(emptyBindingDraft(this.selected?.id ?? ''), this.#deps.files, this.errors);
	}

	closeNewBinding(): void {
		this.newBinding = null;
	}

	/** Creates a binding from the form; resolves to whether it was created. */
	async createBinding(): Promise<boolean> {
		const form = this.newBinding;
		if (!form?.validate()) return false;
		const { draft } = form;
		if (draft.folder) this.folderNames[draft.folder.id] = draft.folder.name;
		const created = await this.errors.run(() =>
			this.#deps.api.createBinding({
				componentId: draft.componentId,
				trigger: draft.trigger,
				priority: numberField(draft.priority) ?? 0,
				enabled: draft.enabled,
				failOpen: draft.failOpen,
				filter: filterFromDraft(draft)
			})
		);
		if (!created) return false;
		if (this.newBinding === form) this.newBinding = null;
		await this.reload();
		return true;
	}

	/** "exif_extractor v2". */
	componentLabel(componentId: string): string {
		const component = this.components.find((c) => c.id === componentId);
		return component ? `${component.name} v${component.version}` : 'A removed component';
	}

	#row(binding: HookBinding, components: readonly HookComponent[]): HookBindingVM {
		return new HookBindingVM({
			api: this.#deps.api,
			binding,
			components,
			errors: this.errors,
			files: this.#deps.files,
			folderName: (folderId) => this.folderNames[folderId],
			onChanged: () => this.reload()
		});
	}

	/** Looks up the names of filter folders not named yet; one that fails stays unnamed (null). */
	async #nameFolders(): Promise<void> {
		const ids = new Set(
			this.bindings.map((row) => row.binding.filter.folderId).filter((id): id is string => !!id && !(id in this.folderNames))
		);
		await Promise.all(
			[...ids].map(async (id) => {
				this.folderNames[id] = await this.#deps.files.getFile(id).then(
					(file) => file.name,
					() => null
				);
			})
		);
	}
}

/** Why an upload cannot be sent, or null. */
function uploadProblem(name: string, file: File | null): string | null {
	if (!isHookName(name)) return 'The name must start with a lowercase letter, then lowercase letters, digits or _ (at most 123).';
	if (!file) return 'Choose a .wasm component file.';
	return null;
}
