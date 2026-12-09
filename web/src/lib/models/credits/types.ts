import type { Schema } from '$lib/api/generated';

/** The balance (winston, as a decimal string) and one page of the ledger, newest first. */
export type Credits = Schema<'Credits'>;
export type LedgerEntry = Schema<'LedgerEntry'>;
export type LedgerKind = Schema<'LedgerKind'>;

/** Winston in one AR. */
export const WINSTON_PER_AR = 1_000_000_000_000n;

/**
 * `winston` (a decimal string, as the API sends amounts) in AR with up to 12 decimals and no
 * trailing zeros, e.g. `1.5` for `1500000000000`. Exact: no floating point.
 */
export function formatAr(winston: string): string {
	const value = BigInt(winston);
	const whole = value / WINSTON_PER_AR;
	const fraction = (value % WINSTON_PER_AR).toString().padStart(12, '0').replace(/0+$/, '');
	return fraction ? `${whole}.${fraction}` : whole.toString();
}
