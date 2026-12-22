import { presentError, type PresentedError } from './presentError';

export interface Timers {
	setTimeout(callback: () => void, ms: number): unknown;
	clearTimeout(handle: unknown): void;
}

/** setTimeout stores its delay as a signed 32-bit integer; a longer delay fires at once. */
export const MAX_TIMER_DELAY_MS = 2_147_483_647;

export const browserTimers: Timers = {
	setTimeout: (callback, ms) => globalThis.setTimeout(callback, ms),
	clearTimeout: (handle) => globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>)
};

/**
 * Runs a screen's commands and presents their failures. A command updates the screen's state
 * only after its API call succeeded, so a failure leaves the previous state on screen. The
 * presenter shows the problem title and offers a retry for transient failures, after the
 * server's `Retry-After` delay if it sent one. A retry re-runs the whole command:
 *
 *     reload = () => this.errors.run(async () => { this.items = await this.#api.list(); });
 */
export class ErrorPresenterVM {
	error = $state<PresentedError | null>(null);
	busy = $state(false);
	/** False while a `Retry-After` delay is still running. */
	retryReady = $state(false);

	readonly #timers: Timers;
	#lastAction: (() => Promise<unknown>) | null = null;
	#timer: unknown = null;

	constructor(timers: Timers = browserTimers) {
		this.#timers = timers;
	}

	get canRetry(): boolean {
		return this.error?.retryable === true && this.retryReady && !this.busy;
	}

	/** Runs `action`; resolves to its value, or to undefined when it failed (the error is shown). */
	async run<T>(action: () => Promise<T>): Promise<T | undefined> {
		this.#lastAction = action;
		this.busy = true;
		try {
			const value = await action();
			this.#clear();
			return value;
		} catch (error) {
			this.#show(presentError(error));
			return undefined;
		} finally {
			this.busy = false;
		}
	}

	/** Re-runs the last action when the shown error allows it. */
	async retry(): Promise<void> {
		if (this.canRetry && this.#lastAction) await this.run(this.#lastAction);
	}

	dismiss(): void {
		this.#clear();
	}

	#show(error: PresentedError): void {
		this.#cancelTimer();
		this.error = error;
		const waitSeconds = error.retryAfterSeconds ?? 0;
		this.retryReady = waitSeconds === 0;
		if (waitSeconds > 0) {
			this.#timer = this.#timers.setTimeout(() => {
				this.retryReady = true;
				this.#timer = null;
			}, Math.min(waitSeconds * 1000, MAX_TIMER_DELAY_MS));
		}
	}

	#clear(): void {
		this.#cancelTimer();
		this.error = null;
		this.retryReady = false;
	}

	#cancelTimer(): void {
		if (this.#timer !== null) this.#timers.clearTimeout(this.#timer);
		this.#timer = null;
	}
}
