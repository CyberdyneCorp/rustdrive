const DAY_MS = 86_400_000;

/** The ISO time `days` days after `now` (epoch milliseconds), or null for no expiry. */
export function expiresAfterDays(now: number, days: number | null): string | null {
	return days === null ? null : new Date(now + days * DAY_MS).toISOString();
}

/** `now` as an ISO time. */
export function isoTime(now: number): string {
	return new Date(now).toISOString();
}
