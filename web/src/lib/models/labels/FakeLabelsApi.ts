import { fail, forbidden, invalid, notFound } from '../fakeRules';
import type { LabelsApi } from './LabelsApi';
import { isLabelColor, isLabelName, type CatalogRole, type Label, type LabelInput, type LabelPatch } from './types';

/**
 * In-memory label catalog and node labels with the server's rules: name and color syntax (400),
 * catalog changes by `role` and node changes without `write` (403), unknown labels and files
 * (404), and case-insensitive duplicate names (409).
 */
export class FakeLabelsApi implements LabelsApi {
	readonly labels = new Map<string, Label>();
	/** Label ids by file id. A file must be added before it can be used. */
	readonly attached = new Map<string, Set<string>>();
	/** Files the caller can read but not write (a viewer). */
	readonly readOnly = new Set<string>();
	role: CatalogRole = 'admin';
	#next = 1;

	addFile(fileId: string): void {
		if (!this.attached.has(fileId)) this.attached.set(fileId, new Set());
	}

	async listLabels(): Promise<Label[]> {
		return [...this.labels.values()].sort((a, b) => a.name.localeCompare(b.name));
	}

	async createLabel(input: LabelInput): Promise<Label> {
		if (this.role === 'guest') forbidden();
		this.#checkInput(input.name, input.color);
		const label: Label = { id: `label-${this.#next++}`, ...input };
		this.labels.set(label.id, label);
		return label;
	}

	async updateLabel(labelId: string, patch: LabelPatch): Promise<Label> {
		if (this.role !== 'admin') forbidden();
		const label = this.labels.get(labelId) ?? notFound();
		const updated = { ...label, ...patch };
		this.#checkInput(updated.name, updated.color, labelId);
		this.labels.set(labelId, updated);
		return updated;
	}

	async deleteLabel(labelId: string): Promise<void> {
		if (this.role !== 'admin') forbidden();
		if (!this.labels.delete(labelId)) notFound();
		for (const ids of this.attached.values()) ids.delete(labelId);
	}

	async labelsOf(fileId: string): Promise<Label[]> {
		return [...this.#ids(fileId)].map((id) => this.labels.get(id)!);
	}

	async attachLabel(fileId: string, labelName: string): Promise<void> {
		const ids = this.#writable(fileId);
		ids.add(this.#byName(labelName).id);
	}

	async detachLabel(fileId: string, labelName: string): Promise<void> {
		const ids = this.#writable(fileId);
		ids.delete(this.#byName(labelName).id);
	}

	#checkInput(name: string, color: string, selfId?: string): void {
		if (!isLabelName(name) || !isLabelColor(color)) invalid('Invalid label.');
		const clash = [...this.labels.values()].some((l) => l.id !== selfId && l.name.toLowerCase() === name.toLowerCase());
		if (clash) fail(409, 'name_conflict', 'A label with that name already exists.');
	}

	#ids(fileId: string): Set<string> {
		return this.attached.get(fileId) ?? notFound();
	}

	#writable(fileId: string): Set<string> {
		const ids = this.#ids(fileId);
		if (this.readOnly.has(fileId)) forbidden();
		return ids;
	}

	#byName(name: string): Label {
		const wanted = name.toLowerCase();
		return [...this.labels.values()].find((l) => l.name.toLowerCase() === wanted) ?? notFound();
	}
}
