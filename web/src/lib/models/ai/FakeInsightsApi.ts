import type { InsightsApi } from './InsightsApi';
import type { Insights, InsightsAnswer } from './types';

interface Call {
	method: 'read' | 'request' | 'remove';
	fileId: string;
	signal?: AbortSignal;
	settle: (answer: InsightsAnswer | Error) => void;
}

/**
 * Insights for view-model tests. A call takes the next scripted answer of its file (an Error
 * rejects); without one it stays open until the test settles it, so a test can answer late.
 */
export class FakeInsightsApi implements InsightsApi {
	/** Every call, as `method:fileId`. */
	readonly calls: string[] = [];
	readonly open: Call[] = [];
	readonly #script = new Map<string, Array<InsightsAnswer | Error>>();

	/** Appends answers for `fileId`, given in order to its calls; a deletion takes any but an Error as success. */
	answer(fileId: string, ...answers: Array<InsightsAnswer | Error>): void {
		this.#script.set(fileId, [...(this.#script.get(fileId) ?? []), ...answers]);
	}

	/** Settles the oldest open call for `fileId`. */
	settle(fileId: string, answer: InsightsAnswer | Error): void {
		const index = this.open.findIndex((call) => call.fileId === fileId);
		if (index < 0) throw new Error(`no open insights call for ${fileId}`);
		this.open.splice(index, 1)[0]!.settle(answer);
	}

	read(fileId: string, signal?: AbortSignal): Promise<InsightsAnswer> {
		return this.#call('read', fileId, signal);
	}

	request(fileId: string): Promise<InsightsAnswer> {
		return this.#call('request', fileId);
	}

	async remove(fileId: string): Promise<void> {
		await this.#call('remove', fileId);
	}

	#call(method: Call['method'], fileId: string, signal?: AbortSignal): Promise<InsightsAnswer> {
		this.calls.push(`${method}:${fileId}`);
		return new Promise((resolve, reject) => {
			const settle = (answer: InsightsAnswer | Error) => (answer instanceof Error ? reject(answer) : resolve(answer));
			const next = this.#script.get(fileId)?.shift();
			if (next) settle(next);
			else this.open.push({ method, fileId, signal, settle });
		});
	}
}

export const MAKING: InsightsAnswer = { kind: 'pending', state: 'making', retryAfterSeconds: 2 };
export const WAITING: InsightsAnswer = { kind: 'pending', state: 'waiting', retryAfterSeconds: 60 };
export const NONE: InsightsAnswer = { kind: 'none', reason: null, retryAfterSeconds: 0 };

/** Insights of `fileId`, with `changes`. */
export function insightsOf(fileId: string, changes: Partial<Insights> = {}): InsightsAnswer {
	return {
		kind: 'ready',
		insights: {
			fileId,
			versionId: `version-of-${fileId}`,
			summary: `A summary of ${fileId}.`,
			language: 'en',
			suggestedLabels: [],
			truncated: false,
			outdated: false,
			models: ['chat-v1'],
			provider: 'example',
			madeAt: '2026-12-22T10:00:00Z',
			...changes
		}
	};
}
