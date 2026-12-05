import { ApiError } from '../problem';
import type { Change, ChangeList, ChangesApi } from './ChangesApi';

/** A feed of numbered events; cursor `cN` means "after event N". */
export class FakeChangesApi implements ChangesApi {
	readonly events: Change[] = [];
	readonly requests: string[] = [];
	expiredBefore = 0;
	failWith: unknown = null;

	async startCursor(): Promise<string> {
		this.requests.push('start');
		return `c${this.events.length}`;
	}

	async listChanges(cursor: string): Promise<ChangeList> {
		this.requests.push(cursor);
		if (this.failWith) throw this.failWith;
		const after = Number(cursor.slice(1));
		if (after < this.expiredBefore) {
			throw new ApiError({ status: 410, code: 'cursor_expired', title: 'Cursor expired' });
		}
		return {
			changes: this.events.slice(after),
			nextCursor: `c${this.events.length}`,
			upToDate: true
		};
	}
}
