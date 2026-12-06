import type { ErrorPresenterVM } from '../ErrorPresenterVM.svelte';
import { RootFolderPickerVM, type PickerDriveApi } from '../accessKeys/RootFolderPickerVM.svelte';
import { bindingDraftProblem, type BindingDraft } from './bindingDraft';

/** The binding form shared by "new binding" and editing one: the draft, its check, and the folder picker. */
export class BindingFormVM {
	draft: BindingDraft;
	formError = $state<string | null>(null);
	picker = $state<RootFolderPickerVM | null>(null);
	readonly #files: PickerDriveApi;
	readonly #errors: ErrorPresenterVM;

	constructor(draft: BindingDraft, files: PickerDriveApi, errors: ErrorPresenterVM) {
		this.draft = $state(draft);
		this.#files = files;
		this.#errors = errors;
	}

	/** Checks the draft; true when it can be sent. */
	validate(): boolean {
		this.formError = bindingDraftProblem(this.draft);
		return this.formError === null;
	}

	async openPicker(): Promise<void> {
		const picker = new RootFolderPickerVM(this.#files, this.#errors);
		this.picker = picker;
		await picker.open();
	}

	/** Takes the picker's highlighted folder as the filter folder and closes the picker. */
	usePickedFolder(): void {
		const picked = this.picker?.picked;
		if (!picked) return;
		this.draft.folder = picked;
		this.picker = null;
	}

	closePicker(): void {
		this.picker = null;
	}

	clearFolder(): void {
		this.draft.folder = null;
	}
}
