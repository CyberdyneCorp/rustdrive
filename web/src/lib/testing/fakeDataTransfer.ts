import { fireEvent } from '@testing-library/svelte';

/** A drag's DataTransfer, which jsdom does not have. */
export class FakeDataTransfer {
	dropEffect = 'none';
	effectAllowed = 'all';
	/** The text of the picture under the pointer. */
	picture: string | null = null;
	readonly files: File[];
	readonly items: Array<{ kind: string; getAsFile: () => File }>;
	readonly #data = new Map<string, string>();

	constructor(files: File[] = []) {
		this.files = files;
		this.items = files.map((file) => ({ kind: 'file', getAsFile: () => file }));
	}

	/** A drag of selected text. */
	static text(text: string): FakeDataTransfer {
		const data = new FakeDataTransfer();
		data.setData('text/plain', text);
		return data;
	}

	get types(): string[] {
		return [...this.#data.keys(), ...(this.files.length > 0 ? ['Files'] : [])];
	}

	setData(type: string, value: string): void {
		this.#data.set(type, value);
	}

	getData(type: string): string {
		return this.#data.get(type) ?? '';
	}

	setDragImage(element: Element): void {
		this.picture = element.textContent;
	}
}

/** Starts dragging `source`, pressed at `handle`; returns the drag, or null when it did not start. */
export async function pickUp(source: Element, handle: Element = source): Promise<FakeDataTransfer | null> {
	const dataTransfer = new FakeDataTransfer();
	await fireEvent.pointerDown(handle);
	const started = await fireEvent.dragStart(source, { dataTransfer });
	return started && dataTransfer.types.length > 0 ? dataTransfer : null;
}

/** Moves a drag over `target`; returns whether something there takes it. */
export async function dragOver(target: Element, dataTransfer: FakeDataTransfer): Promise<boolean> {
	await fireEvent.dragOver(target, { dataTransfer });
	return dataTransfer.dropEffect !== 'none';
}

/** Moves a drag over `target` and drops it there. */
export async function dropOn(target: Element, dataTransfer: FakeDataTransfer): Promise<void> {
	await dragOver(target, dataTransfer);
	await fireEvent.drop(target, { dataTransfer });
}
