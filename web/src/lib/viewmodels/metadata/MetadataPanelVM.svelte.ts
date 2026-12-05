import type { Schema } from '$lib/api/generated';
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

type Access = Schema<'Access'>;

export type MetadataEditor = SchemaFormVM | JsonDocumentVM;

export interface MetadataPanelDeps {
	metadata: MetadataApi;
	/** Tells the caller's access to the file's drive, so a viewer gets the panel read-only. */
	drives?: Pick<DriveApi, 'getDrive'>;
	timers?: Timers;
}

const hasStatus = (error: unknown, status: number) => error instanceof ApiError && error.status === status;

/** Whether drive access allows writing; unknown access (a file shared on its own) is decided by the server. */
const writes = (access: Access | undefined) => access === undefined || access === 'write' || access === 'manage';

function upsert(documents: MetadataDocument[], document: MetadataDocument): MetadataDocument[] {
	const others = documents.filter((d) => d.namespace !== document.namespace);
	return [...others, document].sort((a, b) => a.namespace.localeCompare(b.namespace));
}

/**
 * The metadata panel of one file (web-metadata spec): every namespace the caller can read, plus
 * the namespaces with a registered schema for a writer to fill in. A namespace with a schema is
 * edited through a generated form (`SchemaFormVM`), any other through the JSON editor.
 *
 * Saving replaces the document with `If-Match` set to the ETag it was read with. A 412 sets
 * `conflict` and keeps the editor as it is until the user reloads; a 422 shows the violations on
 * the editor. The panel (`editable`) is read-only for `hook.*` and `system.*` namespaces, for a caller whose
 * drive access is `read` or `comment`, and after the server answered a write with 403.
 */
export class MetadataPanelVM {
	fileId = $state<string | null>(null);
	documents = $state<MetadataDocument[]>([]);
	schemas = $state<MetadataSchema[]>([]);
	selected = $state<string | null>(null);
	/** The stored document of the selected namespace; null for one not written yet. */
	current = $state<MetadataDocument | null>(null);
	editor = $state<MetadataEditor | null>(null);
	/** False when the caller may only read the file. */
	canWrite = $state(true);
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

	constructor(deps: MetadataPanelDeps) {
		this.#deps = deps;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	/** The stored namespaces, and for a writer the ones a schema describes, sorted. */
	get namespaces(): string[] {
		const described = this.canWrite ? this.schemas.map((s) => s.namespace).filter(isUserWritable) : [];
		const names = [...this.documents.map((d) => d.namespace), ...described, ...(this.selected ? [this.selected] : [])];
		return names.filter((name, index) => names.indexOf(name) === index).sort();
	}

	/** Whether the selected namespace can be changed by this caller. */
	get editable(): boolean {
		return this.canWrite && this.selected !== null && isUserWritable(this.selected);
	}

	get canSave(): boolean {
		const editor = this.editor;
		return this.editable && !this.saving && editor !== null && editor.dirty && editor.valid;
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
		await this.errors.run(async () => {
			const [documents, schemas, access] = await Promise.all([
				this.#documents(fileId),
				this.#deps.metadata.listSchemas(),
				this.#driveAccess(driveId)
			]);
			this.notFound = documents === null;
			this.documents = [...(documents ?? [])].sort((a, b) => a.namespace.localeCompare(b.namespace));
			this.schemas = schemas;
			this.canWrite = writes(access) && !this.#denied;
			this.#reselect();
		});
	}

	/** Shows `namespace`'s document (an empty one when it has none yet) in its editor. */
	select(namespace: string): void {
		this.selected = namespace;
		this.conflict = false;
		this.current = this.documents.find((d) => d.namespace === namespace) ?? null;
		this.editor = this.#editorFor(namespace, this.current?.doc ?? {});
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
			this.select(namespace);
		}
		return this.namespaceError === null;
	}

	/** Replaces the selected document with the editor's content. */
	async save(): Promise<void> {
		const { fileId, selected, editor } = this;
		if (!fileId || !selected || !editor || !this.canSave) return;
		const doc = editor.toDocument();
		if (!doc) return;
		const saved = await this.#write(editor, () =>
			this.#deps.metadata.putDocument(fileId, selected, doc, this.current?.etag)
		);
		if (saved && this.selected === selected && this.fileId === fileId) {
			this.documents = upsert(this.documents, saved);
			this.select(selected);
		}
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
		this.documents = this.documents.filter((d) => d.namespace !== selected);
		this.#reselect();
	}

	/** After a 412: shows the latest document of the selected namespace, dropping the user's input. */
	async reload(): Promise<void> {
		const { fileId, selected } = this;
		if (!fileId || !selected) return;
		await this.errors.run(async () => {
			const latest = await this.#deps.metadata.getDocument(fileId, selected).catch((error: unknown) => {
				if (hasStatus(error, 404)) return null;
				throw error;
			});
			const others = this.documents.filter((d) => d.namespace !== selected);
			this.documents = latest ? upsert(others, latest) : others;
			this.select(selected);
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
		this.notFound = false;
		this.selected = null;
		this.current = null;
		this.editor = null;
		this.conflict = false;
		this.namespaceError = null;
	}

	/** Keeps the selection, with fresh data, while it has a document or (for a writer) a schema. */
	#reselect(): void {
		const selected = this.selected;
		const stored = this.documents.some((d) => d.namespace === selected);
		if (selected && (stored || (this.editable && this.#schema(selected)))) {
			this.select(selected);
		} else {
			this.selected = null;
			this.current = null;
			this.editor = null;
		}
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

	async #driveAccess(driveId: string | undefined): Promise<Access | undefined> {
		if (!driveId || !this.#deps.drives) return undefined;
		return this.#deps.drives.getDrive(driveId).then(
			(drive) => drive.access,
			() => undefined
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
