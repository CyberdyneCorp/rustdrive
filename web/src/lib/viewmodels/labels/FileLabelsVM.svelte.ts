import type { LabelsApi } from '$lib/models/labels/LabelsApi';
import { isLabelColor, isLabelName, type Label } from '$lib/models/labels/types';
import { ApiError } from '$lib/models/problem';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';

export interface FileLabelsVMOptions {
	labels: LabelsApi;
	/** Called after a label was attached or detached, e.g. to reload a listing. */
	onChanged?: (fileId: string) => void;
	timers?: Timers;
}

/** A new label's color until the user picks one. */
export const DEFAULT_LABEL_COLOR = '#1a73e8';

function byName(a: Label, b: Label): number {
	return a.name.localeCompare(b.name, undefined, { sensitivity: 'base' });
}

function isForbidden(error: unknown): boolean {
	return error instanceof ApiError && error.status === 403;
}

/**
 * The labels of one file or folder as chips, and attaching and detaching them (labels spec). The
 * server decides who may: a 403 (read but not `write`) turns the chips read-only instead of
 * showing an error. A label not in the catalog yet can be created and attached in one step.
 */
export class FileLabelsVM {
	fileId = $state<string | null>(null);
	/** The labels on the file, by name. */
	attached = $state<Label[]>([]);
	/** Whether `attached` is known: false while loading and after a failure to load. */
	loaded = $state(false);
	/** The tenant's catalog. */
	catalog = $state<Label[]>([]);
	/** The caller cannot change this file's labels (the API answered 403). */
	readOnly = $state(false);
	busy = $state(false);
	/** Why the new-label input was not accepted, or null. */
	inputError = $state<string | null>(null);

	readonly errors: ErrorPresenterVM;
	readonly #api: LabelsApi;
	readonly #onChanged: (fileId: string) => void;
	/** Counts opens, so the answer for a previous file is dropped. */
	#generation = 0;

	constructor(options: FileLabelsVMOptions) {
		this.#api = options.labels;
		this.#onChanged = options.onChanged ?? (() => undefined);
		this.errors = new ErrorPresenterVM(options.timers);
	}

	/** Catalog labels the file does not carry yet. */
	get available(): Label[] {
		return this.catalog.filter((label) => !this.attached.some((on) => on.id === label.id));
	}

	async open(fileId: string): Promise<void> {
		const generation = ++this.#generation;
		this.fileId = fileId;
		this.attached = [];
		this.loaded = false;
		this.readOnly = false;
		this.inputError = null;
		// The state is set inside the command, so the presenter's retry shows what it loaded.
		await this.errors.run(async () => {
			const [attached, catalog] = await Promise.all([this.#api.labelsOf(fileId), this.#api.listLabels()]);
			if (generation !== this.#generation) return;
			this.attached = [...attached].sort(byName);
			this.loaded = true;
			this.catalog = [...catalog].sort(byName);
		});
	}

	attach(label: Label): Promise<boolean> {
		return this.#change((fileId) => this.#api.attachLabel(fileId, label.id), (on) => [...on.filter((l) => l.id !== label.id), label]);
	}

	detach(label: Label): Promise<boolean> {
		return this.#change((fileId) => this.#api.detachLabel(fileId, label.id), (on) => on.filter((l) => l.id !== label.id));
	}

	/** Attaches the catalog label named `name` (any case), creating it first when there is none. */
	async attachByName(name: string, color = DEFAULT_LABEL_COLOR): Promise<boolean> {
		const trimmed = name.trim();
		const known = this.catalog.find((label) => label.name.toLowerCase() === trimmed.toLowerCase());
		if (known) return this.attach(known);
		if (!isLabelName(trimmed) || !isLabelColor(color)) {
			this.inputError = 'Use up to 64 letters, digits, - and _, and a #rrggbb color.';
			return false;
		}
		const created = await this.errors.run(() => this.#api.createLabel({ name: trimmed, color }));
		if (!created) return false;
		this.catalog = [...this.catalog, created].sort(byName);
		return this.attach(created);
	}

	/** Runs `call` on the open file; a retry of a failed change re-runs all of it. */
	async #change(call: (fileId: string) => Promise<void>, next: (on: Label[]) => Label[]): Promise<boolean> {
		const fileId = this.fileId;
		if (!fileId || this.readOnly) return false;
		this.busy = true;
		this.inputError = null;
		const done = await this.errors.run(async () => {
			if (!(await this.#allowed(call(fileId))) || fileId !== this.fileId) return false;
			this.attached = next(this.attached).sort(byName);
			this.#onChanged(fileId);
			return true;
		});
		this.busy = false;
		return done === true;
	}

	/** True once `change` succeeded; false (and read-only) on a 403; other failures reject. */
	async #allowed(change: Promise<void>): Promise<boolean> {
		try {
			await change;
			return true;
		} catch (error) {
			if (!isForbidden(error)) throw error;
			this.readOnly = true;
			return false;
		}
	}
}
