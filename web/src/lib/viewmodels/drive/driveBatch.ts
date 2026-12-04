import { presentError, type PresentedError } from '../presentError';

/** An item an operation could not handle, e.g. a rename that hit an existing name. */
export interface OperationFailure {
	name: string;
	error: PresentedError;
}

/**
 * Runs `operation` on each item in turn and collects the failures, so one conflict does not
 * stop the rest of a multi-select move, copy or trash.
 */
export async function forEachItem<T extends { name: string }>(
	items: readonly T[],
	operation: (item: T) => Promise<unknown>
): Promise<OperationFailure[]> {
	const failures: OperationFailure[] = [];
	for (const item of items) {
		try {
			await operation(item);
		} catch (error) {
			failures.push({ name: item.name, error: presentError(error) });
		}
	}
	return failures;
}
