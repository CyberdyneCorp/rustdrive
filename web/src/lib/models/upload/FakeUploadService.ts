import type { StoredUpload, UploadEvents, UploadHandle, UploadService, UploadTarget } from './UploadService';

/** One upload the fake started; the test drives its events. */
export class FakeUpload implements UploadHandle {
	readonly file: File;
	readonly target: UploadTarget;
	readonly events: UploadEvents;
	state: 'running' | 'paused' | 'cancelled' = 'running';
	resumes = 0;

	constructor(file: File, target: UploadTarget, events: UploadEvents) {
		this.file = file;
		this.target = target;
		this.events = events;
	}

	async pause(): Promise<void> {
		this.state = 'paused';
	}

	resume(): void {
		this.state = 'running';
		this.resumes += 1;
	}

	async cancel(): Promise<void> {
		this.state = 'cancelled';
	}
}

/** An UploadService whose uploads only progress when the test says so. */
export class FakeUploadService implements UploadService {
	readonly started: FakeUpload[] = [];
	storedUploads: StoredUpload[] = [];
	readonly discarded: string[] = [];

	start(file: File, target: UploadTarget, events: UploadEvents): UploadHandle {
		const upload = new FakeUpload(file, target, events);
		this.started.push(upload);
		return upload;
	}

	async stored(): Promise<StoredUpload[]> {
		return this.storedUploads;
	}

	async discard(upload: StoredUpload): Promise<void> {
		this.discarded.push(upload.key);
		this.storedUploads = this.storedUploads.filter((u) => u.key !== upload.key);
	}
}
