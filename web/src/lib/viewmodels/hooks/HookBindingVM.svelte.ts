import type { HooksApi } from '$lib/models/hooks/HooksApi';
import type { HookBinding, HookBindingPatch, HookComponent } from '$lib/models/hooks/types';
import { ApiError } from '$lib/models/problem';
import type { ErrorPresenterVM } from '../ErrorPresenterVM.svelte';
import type { PickerDriveApi } from '../accessKeys/RootFolderPickerVM.svelte';
import { draftFromBinding, failOpenFromDraft, filterFromDraft, numberField } from './bindingDraft';
import { BindingFormVM } from './BindingFormVM.svelte';

export interface HookBindingDeps {
	api: Pick<HooksApi, 'updateBinding' | 'removeBinding'>;
	binding: HookBinding;
	/** Every stored component version: the bound one and the versions it can move to. */
	components: readonly HookComponent[];
	/** The screen's presenter: a row's failures show where the screen shows its own. */
	errors: ErrorPresenterVM;
	files: PickerDriveApi;
	/** The filter folder's name: undefined while unknown, null when it can no longer be opened. */
	folderName: (folderId: string) => string | null | undefined;
	/** Called after a change the rest of the screen depends on (component states, the list). */
	onChanged: () => Promise<void>;
}

function ignoreNotFound(error: unknown): void {
	if (!(error instanceof ApiError && error.status === 404)) throw error;
}

/**
 * One binding: enable or disable it, edit its filter, priority and fail-open setting, roll it
 * back (or forward) by rebinding another version of the same component, and remove it after a
 * confirmation.
 */
export class HookBindingVM {
	binding: HookBinding;
	/** The edit form while it is open. */
	form = $state<BindingFormVM | null>(null);
	confirmingRemove = $state(false);
	readonly #deps: HookBindingDeps;

	constructor(deps: HookBindingDeps) {
		this.#deps = deps;
		this.binding = $state(deps.binding);
	}

	get component(): HookComponent | undefined {
		return this.#deps.components.find((c) => c.id === this.binding.componentId);
	}

	/** The other versions of the bound component, newest first: the rebinding targets. */
	get otherVersions(): HookComponent[] {
		const bound = this.component;
		if (!bound) return [];
		return this.#deps.components.filter((c) => c.name === bound.name && c.id !== bound.id).sort((a, b) => b.version - a.version);
	}

	get folderName(): string | null | undefined {
		const folderId = this.binding.filter.folderId;
		return folderId ? this.#deps.folderName(folderId) : undefined;
	}

	async setEnabled(enabled: boolean): Promise<void> {
		await this.#update({ enabled });
	}

	/** Moves the binding to another version of its component: the rollback path. */
	async rebind(componentId: string): Promise<void> {
		if (!this.otherVersions.some((c) => c.id === componentId)) return;
		if (await this.#update({ componentId })) await this.#deps.onChanged();
	}

	startEdit(): void {
		const draft = draftFromBinding(this.binding, this.folderName);
		this.form = new BindingFormVM(draft, this.#deps.files, this.#deps.errors);
	}

	cancelEdit(): void {
		this.form = null;
	}

	/** Saves the edit form; resolves to whether it was saved. */
	async saveEdit(): Promise<boolean> {
		const form = this.form;
		if (!form?.validate()) return false;
		const { draft } = form;
		const saved = await this.#update({
			priority: numberField(draft.priority) ?? 0,
			failOpen: failOpenFromDraft(draft),
			filter: filterFromDraft(draft)
		});
		if (saved && this.form === form) this.form = null;
		return saved;
	}

	askRemove(): void {
		this.confirmingRemove = true;
	}

	cancelRemove(): void {
		this.confirmingRemove = false;
	}

	/** Removes the binding (already gone elsewhere: 404, also fine). */
	async confirmRemove(): Promise<void> {
		const removed = await this.#deps.errors.run(async () => {
			await this.#deps.api.removeBinding(this.binding.id).catch(ignoreNotFound);
			return true;
		});
		this.confirmingRemove = false;
		if (removed) await this.#deps.onChanged();
	}

	async #update(patch: HookBindingPatch): Promise<boolean> {
		const updated = await this.#deps.errors.run(() => this.#deps.api.updateBinding(this.binding.id, patch));
		if (updated) this.binding = updated;
		return updated !== undefined;
	}
}
