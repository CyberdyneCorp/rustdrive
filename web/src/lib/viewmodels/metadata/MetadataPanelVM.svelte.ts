import { SvelteMap } from 'svelte/reactivity';
import type { ChangeBatch, ChangeSource } from '$lib/models/changes/ChangeFeed';
import type { DriveApi } from '$lib/models/drive/DriveApi';
import type { MetadataApi } from '$lib/models/metadata/MetadataApi';
import {
	isNamespace,
	isUserWritable,
	SchemaViolationError,
	type MetadataDoc,
	type MetadataDocument,
	type MetadataSchema
} from '$lib/models/metadata/types';
import { ApiError } from '$lib/models/problem';
import { ErrorPresenterVM, type Timers } from '../ErrorPresenterVM.svelte';
import { JsonDocumentVM } from './JsonDocumentVM.svelte';
import { SchemaFormVM } from './SchemaFormVM.svelte';
import { schemaFields } from './schemaFields';

export type MetadataEditor = SchemaFormVM | JsonDocumentVM;

export interface MetadataPanelDeps {
	metadata: MetadataApi;
	/** Tells the caller's access to the file's drive, so a viewer gets the panel read-only. */
	drives?: Pick<DriveApi, 'getDrive'>;
	timers?: Timers;
}

const hasStatus = (error: unknown, status: number) => error instanceof ApiError && error.status === status;

function upsert(documents: MetadataDocument[], document: MetadataDocument): MetadataDocument[] {
	const others = documents.filter((d) => d.namespace !== document.namespace);
	return [...others, document].sort((a, b) => a.namespace.localeCompare(b.namespace));
}

/** What `open` loads: the file's documents (null when the file is not there), the schemas, write access. */
type Loaded = [MetadataDocument[] | null, MetadataSchema[], boolean];

/** Unsaved input in a namespace the user switched away from, with the document it was read from. */
interface Draft {
	editor: MetadataEditor;
	current: MetadataDocument | null;
}

/**
 * The metadata panel of one file (web-metadata spec): every namespace the caller can read, plus
 * the namespaces with a registered schema for a writer to fill in. A namespace with a schema is
 * edited through a generated form (`SchemaFormVM`), any other through the JSON editor.
 *
 * Saving replaces the document with `If-Match` set to the ETag it was read with; a namespace not
 * listed is read first, and read again right before a create, so an existing document is never
 * replaced without its ETag. A 412 sets `conflict` and keeps the editor as it is until the user
 * reloads; a 422 shows the violations on the editor. Unsaved input survives switching namespaces.
 * The panel is read-only until the caller's drive access is known to be `write` or `manage` (a
 * file opened without a drive is left to the server), for `hook.*` and `system.*` namespaces,
 * and after the server answered a write with 403.
 */
export class MetadataPanelVM {
	fileId = $state<string | null>(null);
	documents = $state<MetadataDocument[]>([]);
	schemas = $state<MetadataSchema[]>([]);
	selected = $state<string | null>(null);
	/** The stored document of the selected namespace; null for one not written yet. */
	current = $state<MetadataDocument | null>(null);
	editor = $state<MetadataEditor | null>(null);
	/** True only once the caller is known to be allowed to write the file. */
	canWrite = $state(false);
	/** The last save or delete met a newer document (412); `reload` fetches it. */
	conflict = $state(false);
	notFound = $state(false);
	saving = $state(false);
	/** Why the namespace last offered to `addNamespace` was refused. */
	namespaceError = $state<string | null>(null);
	readonly errors: ErrorPresenterVM;
	readonly #deps: MetadataPanelDeps;
	#driveId: string | undefined;
	/** The server refused a write on this file (403). */
	#denied = false;
	/** Counts loads, so an older load that answers late does not overwrite a newer one. */
	#loads = 0;
	readonly #drafts = new SvelteMap<string, Draft>();

	constructor(deps: MetadataPanelDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	/** The stored namespaces, and for a writer the ones a schema describes, sorted. */
	get namespaces(): string[] {
		const described = this.canWrite ? this.schemas.map((s) => s.namespace).filter(isUserWritable) : [];
		const names = [
			...this.documents.map((d) => d.namespace),
			...described,
			...this.#drafts.keys(),
			...(this.selected ? [this.selected] : [])
		];
		return names.filter((name, index) => names.indexOf(name) === index).sort();
	}

	/** Whether the selected namespace can be changed by this caller. */
	get editable(): boolean {
		return this.canWrite && this.selected !== null && isUserWritable(this.selected);
	}

	get canSave(): boolean {
		const editor = this.editor;
		return this.editable && !this.saving && !this.conflict && editor !== null && editor.dirty && editor.valid;
	}

	/** `namespace` holds input not saved yet. */
	hasDraft(namespace: string): boolean {
		return this.#drafts.has(namespace) || (this.selected === namespace && this.editor?.dirty === true);
	}

	get canDelete(): boolean {
		return this.editable && !this.saving && this.current !== null;
	}

	/** The selected document was validated against an older schema version than the one a save checks. */
	get schemaUpdate(): { stored: number; latest: number } | null {
		const stored = this.current?.schemaVersion;
		const latest = this.#schema(this.selected)?.version;
		return stored != null && latest !== undefined && stored !== latest ? { stored, latest } : null;
	}

	/** Loads the file's documents and the schemas; `driveId` tells whether the caller may write. */
	async open(fileId: string, driveId?: string): Promise<void> {
		if (fileId !== this.fileId) this.#reset(fileId);
		this.#driveId = driveId;
		const load = ++this.#loads;
		await this.errors.run(async () => {
			const loaded = await this.#load(fileId, driveId).catch((error: unknown) => {
				if (load === this.#loads) throw error;
				return null;
			});
			if (loaded && load === this.#loads) await this.#apply(loaded);
		});
	}

	/**
	 * Shows `namespace` in its editor: unsaved input left there earlier, else its stored document,
	 * read from the server when the list does not have it, else an empty document.
	 */
	async select(namespace: string): Promise<void> {
		this.#stash();
		this.selected = namespace;
		this.conflict = false;
		const draft = this.#drafts.get(namespace);
		const listed = this.documents.find((d) => d.namespace === namespace);
		if (draft) {
			this.#drafts.delete(namespace);
			this.current = draft.current;
			this.editor = draft.editor;
		} else if (listed || !this.fileId) {
			this.#show(namespace, listed ?? null);
		} else {
			await this.#fetchAndShow(this.fileId, namespace);
		}
	}

	/** Starts a document in a namespace the file has none in; returns whether the name was accepted. */
	addNamespace(input: string): boolean {
		const namespace = input.trim();
		if (!isNamespace(namespace)) {
			this.namespaceError = 'Use two lowercase segments, such as legal.contract.';
		} else if (!isUserWritable(namespace)) {
			this.namespaceError = 'hook.* and system.* namespaces are written by Rustdrive, not by users.';
		} else {
			this.namespaceError = null;
			void this.select(namespace);
		}
		return this.namespaceError === null;
	}

	/** Replaces the selected document with the editor's content. */
	async save(): Promise<void> {
		const { fileId, selected, editor, current } = this;
		if (!fileId || !selected || !editor || !this.canSave) return;
		const doc = editor.toDocument();
		if (!doc) return;
		const saved = await this.#write(editor, () => this.#put(fileId, selected, doc, current));
		if (!saved || this.fileId !== fileId) return;
		this.#loads++; // A load still running read the file before this save.
		this.#drafts.delete(selected);
		this.documents = upsert(this.documents, saved);
		if (this.selected === selected) this.#show(selected, saved);
	}

	/** Deletes the selected document, with its ETag. */
	async remove(): Promise<void> {
		const { fileId, selected, current, editor } = this;
		if (!fileId || !selected || !current || !editor || !this.canDelete) return;
		const done = await this.#write(editor, async () => {
			await this.#deps.metadata.deleteDocument(fileId, selected, current.etag);
			return true;
		});
		if (!done || this.fileId !== fileId) return;
		this.#loads++;
		this.#drafts.delete(selected);
		this.documents = this.documents.filter((d) => d.namespace !== selected);
		if (this.selected !== selected) return;
		this.current = null;
		this.editor = null;
		await this.#reselect();
	}

	/** After a 412: shows the latest document of the selected namespace, dropping the user's input. */
	async reload(): Promise<void> {
		const { fileId, selected } = this;
		if (!fileId || !selected) return;
		await this.errors.run(async () => {
			const latest = await this.#stored(fileId, selected);
			if (this.fileId !== fileId || this.selected !== selected) return;
			const others = this.documents.filter((d) => d.namespace !== selected);
			this.documents = latest ? upsert(others, latest) : others;
			this.#show(selected, latest);
		});
	}

	/** Reloads on change-feed batches from `source` until the returned function is called. */
	follow(source: ChangeSource): () => void {
		return source.subscribe((batch) => this.onChanges(batch));
	}

	/** Another writer changed this file's metadata: reload, unless the user is editing (a save then meets 412). */
	onChanges(batch: ChangeBatch): void {
		const fileId = this.fileId;
		if (!fileId || this.saving || this.editor?.dirty) return;
		const changed = batch.changes.some((c) => c.fileId === fileId && c.kind === 'metadata.updated');
		if (batch.resync || changed) void this.open(fileId, this.#driveId);
	}

	#reset(fileId: string): void {
		this.fileId = fileId;
		this.#denied = false;
		this.canWrite = false;
		this.notFound = false;
		this.documents = [];
		this.selected = null;
		this.current = null;
		this.editor = null;
		this.conflict = false;
		this.namespaceError = null;
		this.#drafts.clear();
	}

	#load(fileId: string, driveId: string | undefined): Promise<Loaded> {
		return Promise.all([this.#documents(fileId), this.#deps.metadata.listSchemas(), this.#mayWrite(driveId)]);
	}

	async #apply([documents, schemas, mayWrite]: Loaded): Promise<void> {
		this.notFound = documents === null;
		this.documents = [...(documents ?? [])].sort((a, b) => a.namespace.localeCompare(b.namespace));
		this.schemas = schemas;
		this.canWrite = mayWrite && !this.#denied;
		await this.#reselect();
	}

	/** Keeps the selection, with fresh data, while it has a document, a schema or unsaved input. */
	async #reselect(): Promise<void> {
		const selected = this.selected;
		if (selected && this.#keeps(selected)) {
			await this.select(selected);
		} else {
			this.selected = null;
			this.current = null;
			this.editor = null;
		}
	}

	#keeps(namespace: string): boolean {
		const stored = this.documents.some((d) => d.namespace === namespace);
		return stored || (this.editable && (this.editor?.dirty === true || this.#schema(namespace) !== undefined));
	}

	/** Puts the selected editor aside while it holds unsaved input. */
	#stash(): void {
		const { selected, editor } = this;
		if (selected && editor?.dirty) this.#drafts.set(selected, { editor, current: this.current });
	}

	#show(namespace: string, document: MetadataDocument | null): void {
		this.#drafts.delete(namespace);
		this.selected = namespace;
		this.conflict = false;
		this.current = document;
		this.editor = this.#editorFor(namespace, document?.doc ?? {});
	}

	/** Reads a namespace the list does not have (it may still be stored) before showing it. */
	async #fetchAndShow(fileId: string, namespace: string): Promise<void> {
		this.current = null;
		this.editor = null;
		await this.errors.run(async () => {
			const stored = await this.#stored(fileId, namespace);
			if (this.fileId !== fileId || this.selected !== namespace || this.editor) return;
			if (stored) this.documents = upsert(this.documents, stored);
			this.#show(namespace, stored);
		});
	}

	/** A create (no ETag) first checks that nobody stored the document meanwhile: that is a conflict. */
	async #put(fileId: string, namespace: string, doc: MetadataDoc, current: MetadataDocument | null): Promise<MetadataDocument | null> {
		if (!current && (await this.#stored(fileId, namespace))) {
			this.conflict = true;
			return null;
		}
		return this.#deps.metadata.putDocument(fileId, namespace, doc, current?.etag);
	}

	/** The stored document of `namespace`; null when it has none (404). */
	#stored(fileId: string, namespace: string): Promise<MetadataDocument | null> {
		return this.#deps.metadata.getDocument(fileId, namespace).catch((error: unknown) => {
			if (hasStatus(error, 404)) return null;
			throw error;
		});
	}

	#schema(namespace: string | null): MetadataSchema | undefined {
		return this.schemas.find((s) => s.namespace === namespace);
	}

	#editorFor(namespace: string, doc: MetadataDoc): MetadataEditor {
		const schema = this.#schema(namespace);
		const fields = schema ? schemaFields(schema.schema) : null;
		return fields ? new SchemaFormVM(fields, doc) : new JsonDocumentVM(doc);
	}

	/** The file's documents; null when the file is not there for this caller (404). */
	#documents(fileId: string): Promise<MetadataDocument[] | null> {
		return this.#deps.metadata.listDocuments(fileId).catch((error: unknown) => {
			if (hasStatus(error, 404)) return null;
			throw error;
		});
	}

	/**
	 * Write access needs evidence: drive access `write` or `manage`. Without a drive (a file shared
	 * on its own) the server decides on the first write (403); a failed lookup means read-only.
	 */
	async #mayWrite(driveId: string | undefined): Promise<boolean> {
		if (!driveId || !this.#deps.drives) return true;
		return this.#deps.drives.getDrive(driveId).then(
			(drive) => drive.access === 'write' || drive.access === 'manage',
			() => false
		);
	}

	/** Runs a write: 422 goes to the editor, 412 to `conflict`, 403 makes the panel read-only. */
	async #write<T>(editor: MetadataEditor, action: () => Promise<T>): Promise<T | null | undefined> {
		this.saving = true;
		this.conflict = false;
		try {
			return await this.errors.run(() => action().catch((error: unknown) => this.#writeFailed(error, editor)));
		} finally {
			this.saving = false;
		}
	}

	#writeFailed(error: unknown, editor: MetadataEditor): null {
		if (error instanceof SchemaViolationError) {
			editor.applyViolations(error.violations);
			return null;
		}
		if (hasStatus(error, 412)) {
			this.conflict = true;
			return null;
		}
		if (hasStatus(error, 403)) this.#deny();
		throw error;
	}

	/** The editor keeps what the user typed, read-only from now on. */
	#deny(): void {
		this.#denied = true;
		this.canWrite = false;
	}
}
