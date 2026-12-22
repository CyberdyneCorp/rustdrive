import type { InsightsApi } from '$lib/models/ai/InsightsApi';
import { isFinalReason, type Insights, type InsightsAnswer } from '$lib/models/ai/types';
import type { DriveFile } from '$lib/models/drive/types';
import type { Label } from '$lib/models/labels/types';
import { ApiError } from '$lib/models/problem';
import { browserTimers, ErrorPresenterVM, MAX_TIMER_DELAY_MS, type Timers } from '../ErrorPresenterVM.svelte';
import type { FileLabelsVM } from '../labels/FileLabelsVM.svelte';
import { presentError } from '../presentError';
import type { Clipboard } from '../share/shareSupport';

/** The wait after a read that failed for a passing reason and names no `Retry-After`. */
export const POLL_FAILURE_SECONDS = 30;

/** `hidden`: there is nothing to show or offer. `off`: turned off while the panel was open. */
export type InsightsStatus = 'hidden' | 'loading' | 'none' | 'making' | 'waiting' | 'ready' | 'off';

export type DescribableFile = Pick<DriveFile, 'id' | 'canDescribe'>;

export interface InsightsDeps {
	insights: InsightsApi;
	/** The file's labels, which accepted suggestions join. */
	labels: Pick<FileLabelsVM, 'attached' | 'loaded' | 'readOnly' | 'attach'>;
	clipboard: Clipboard;
	timers?: Timers;
}

/** One stay on one file. An answer that belongs to an earlier one is dropped. */
interface Visit {
	fileId: string;
	abort: AbortController;
}

const ASK_REFUSALS: Readonly<Record<string, string>> = {
	ai_not_allowed: 'This file cannot be described: its type is not supported, or it is in a confidential folder.',
	ai_limit: "Your organization's described files for today are used up. Try again after midnight UTC.",
	rate_limited: 'You asked for many files in a short time. Wait a minute, then try again.',
	conflict: 'A file in the trash cannot be described. Restore it first.',
	forbidden: 'You need write access to have this file described.'
};
const DELETE_REFUSALS: Readonly<Record<string, string>> = {
	conflict: 'These insights are being made again, so nothing was deleted. Try again when they are ready.',
	forbidden: 'You need write access to delete these insights.'
};

function hasStatus(error: unknown, ...statuses: number[]): boolean {
	return error instanceof ApiError && statuses.includes(error.status);
}

/**
 * The AI insights of the previewed file (web-ai-insights spec): asking for them, waiting until
 * they are there, accepting suggested labels and deleting. While the API answers 202 it is read
 * again after its `Retry-After`; `close`, another file and an ended session stop that. Insights
 * live in this object only, and go when the file is left.
 *
 * `canDescribe` stands for write access: without it the insights are read-only.
 */
export class InsightsVM {
	status = $state<InsightsStatus>('hidden');
	insights = $state.raw<Insights | null>(null);
	/** Why an attempt made none. */
	reason = $state<string | null>(null);
	/** Why the last action did nothing, for the cases with a wording of their own. */
	message = $state<string | null>(null);
	/** What a screen reader is told, politely and once. */
	announcement = $state('');
	copied = $state(false);
	readonly errors: ErrorPresenterVM;
	#canDescribe = $state(false);
	/** False while a failed attempt may not be repeated yet. */
	#mayAsk = $state(true);
	#visit: Visit | null = null;
	#timer: unknown = null;
	readonly #deps: InsightsDeps;
	readonly #timers: Timers;

	constructor(deps: InsightsDeps) {
		this.#deps = deps;
		this.#timers = deps.timers ?? browserTimers;
		this.errors = new ErrorPresenterVM(deps.timers);
	}

	/** Whether the panel shows: there are insights, or some are on their way, or the caller may ask. */
	get visible(): boolean {
		if (this.status === 'loading' || this.status === 'none') return this.#canDescribe;
		return this.status !== 'hidden';
	}

	/** Whether Describe is offered. */
	get canAsk(): boolean {
		return this.#canDescribe && this.status === 'none' && !isFinalReason(this.reason);
	}

	/** Whether asking now can do something: not so soon after a failed attempt. */
	get mayAsk(): boolean {
		return this.canAsk && this.#mayAsk;
	}

	/** Never while the API answers 202: a job under way could bring the insights back. */
	get canDelete(): boolean {
		return this.#canDescribe && this.status === 'ready';
	}

	get canAccept(): boolean {
		return this.#canDescribe && !this.#deps.labels.readOnly;
	}

	/** Suggested labels the file does not carry; none until its labels are known. */
	get suggestions(): Label[] {
		const { attached, loaded } = this.#deps.labels;
		if (!loaded || !this.insights) return [];
		return this.insights.suggestedLabels.filter((label) => !attached.some((on) => on.id === label.id));
	}

	/** Shows the insights of `file`; again when its version or `canDescribe` changed. */
	async open(file: DescribableFile): Promise<void> {
		this.close();
		const visit = { fileId: file.id, abort: new AbortController() };
		this.#visit = visit;
		this.#canDescribe = file.canDescribe === true;
		this.status = 'loading';
		await this.errors.run(() => this.#read(visit));
	}

	/** Stops asking and forgets the insights. */
	close(): void {
		this.#visit?.abort.abort();
		this.#visit = null;
		this.#cancelTimer();
		this.#canDescribe = false;
		this.#forget('hidden');
		this.message = null;
		this.announcement = '';
		this.errors.dismiss();
	}

	/** Sends the file to the organization's provider, unless its insights exist. */
	async describe(): Promise<void> {
		if (!this.mayAsk) return;
		await this.#act(ASK_REFUSALS, async (visit) => {
			const answer = await this.#deps.insights.request(visit.fileId);
			if (visit === this.#visit) this.#show(visit, answer, true);
		});
	}

	async remove(): Promise<void> {
		if (!this.canDelete) return;
		await this.#act(DELETE_REFUSALS, async (visit) => {
			await this.#delete(visit);
			if (visit !== this.#visit) return;
			this.#forget('none');
			this.announcement = 'AI insights deleted.';
		});
	}

	/** Attaches a suggested label, as attaching it by hand does. */
	async accept(label: Label): Promise<void> {
		const visit = this.#visit;
		if (!visit || !this.canAccept) return;
		this.message = null;
		const added = await this.#deps.labels.attach(label);
		if (visit !== this.#visit) return;
		if (added) this.announcement = `Label ${label.name} added.`;
		else this.message = `The label ${label.name} was not added.`;
	}

	async copyText(): Promise<void> {
		const text = this.insights?.text;
		if (!text) return;
		this.message = null;
		try {
			await this.#deps.clipboard.writeText(text);
			this.copied = true;
		} catch {
			this.message = 'The text could not be copied. Select it and copy it by hand.';
		}
	}

	/** Runs an action of the user's. A refusal with a wording of its own becomes the message. */
	async #act(refusals: Readonly<Record<string, string>>, action: (visit: Visit) => Promise<void>): Promise<void> {
		const visit = this.#visit;
		if (!visit || this.errors.busy) return;
		await this.errors.run(async () => {
			this.message = null;
			this.announcement = '';
			try {
				await action(visit);
			} catch (error) {
				if (visit !== this.#visit) return;
				const refusal = error instanceof ApiError ? refusals[error.problem.code ?? ''] : undefined;
				if (!refusal) throw error;
				this.message = refusal;
			}
		});
	}

	/** Insights that are gone already count as deleted. After a 409 the panel shows what is under way. */
	async #delete(visit: Visit): Promise<void> {
		try {
			await this.#deps.insights.remove(visit.fileId);
		} catch (error) {
			if (error instanceof ApiError && error.problem.code === 'no_insights') return;
			if (hasStatus(error, 409)) await this.#read(visit).catch(() => undefined);
			throw error;
		}
	}

	/** Reads the insights of `visit`; a file that is gone or no longer readable hides the panel. */
	async #read(visit: Visit): Promise<void> {
		try {
			const answer = await this.#deps.insights.read(visit.fileId, visit.abort.signal);
			if (visit === this.#visit) this.#show(visit, answer);
		} catch (error) {
			if (visit !== this.#visit) return;
			if (!hasStatus(error, 404, 410)) throw error;
			this.#forget('hidden');
		}
	}

	/** A read nobody waits for: a passing failure is tried again, any other ends the polling. */
	async #poll(visit: Visit): Promise<void> {
		try {
			await this.#read(visit);
		} catch (error) {
			const { retryable, retryAfterSeconds } = presentError(error);
			if (retryable) this.#pollAfter(visit, retryAfterSeconds ?? POLL_FAILURE_SECONDS);
			else await this.errors.run(() => Promise.reject(error as Error));
		}
	}

	/** `asked`: the answer to the user's own request, whose outcome is news to them. */
	#show(visit: Visit, answer: InsightsAnswer, asked = false): void {
		const news = asked || this.status === 'making' || this.status === 'waiting';
		this.#cancelTimer();
		switch (answer.kind) {
			case 'ready':
				this.#forget('ready');
				this.insights = answer.insights;
				if (news) this.announcement = 'AI insights are ready.';
				break;
			case 'pending':
				this.#forget(answer.state);
				this.#pollAfter(visit, answer.retryAfterSeconds);
				break;
			case 'none':
				this.#forget('none');
				this.#explain(answer.reason, answer.retryAfterSeconds);
				if (news) this.announcement = 'No AI insights could be made.';
				break;
			case 'off':
				this.#forget(this.visible ? 'off' : 'hidden');
		}
	}

	#explain(reason: string | null, retryAfterSeconds: number): void {
		this.reason = reason;
		this.#mayAsk = retryAfterSeconds === 0;
		if (!this.#mayAsk) this.#after(retryAfterSeconds, () => (this.#mayAsk = true));
	}

	/** Moves to `status` without insights. */
	#forget(status: InsightsStatus): void {
		this.status = status;
		this.insights = null;
		this.reason = null;
		this.copied = false;
		this.#mayAsk = true;
	}

	#pollAfter(visit: Visit, seconds: number): void {
		this.#after(Math.max(1, seconds), () => void this.#poll(visit));
	}

	#after(seconds: number, callback: () => void): void {
		this.#cancelTimer();
		this.#timer = this.#timers.setTimeout(() => {
			this.#timer = null;
			callback();
		}, Math.min(seconds * 1000, MAX_TIMER_DELAY_MS));
	}

	#cancelTimer(): void {
		if (this.#timer !== null) this.#timers.clearTimeout(this.#timer);
		this.#timer = null;
	}
}
