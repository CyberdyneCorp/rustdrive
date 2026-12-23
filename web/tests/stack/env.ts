/**
 * Addresses and the dev user for the stack suite (playwright.stack.config.ts).
 *
 * Reads `deploy/.env.local`, written by deploy/pyloros/seed-dev.sh, when it exists; variables
 * already set in the environment win. Paths are relative to `web/`, where Playwright runs.
 */
import { existsSync } from 'node:fs';
import { resolve } from 'node:path';

export const ENV_FILE = resolve(process.env.RUSTDRIVE_ENV_FILE ?? '../deploy/.env.local');
if (existsSync(ENV_FILE)) process.loadEnvFile(ENV_FILE);

const env = process.env;

/** The web app as the compose `web` profile serves it. */
export const WEB_URL = env.RUSTDRIVE_WEB_URL ?? `http://127.0.0.1:${env.RUSTDRIVE_WEB_HOST_PORT ?? '28080'}`;
/** `rustdrive serve` on the host. */
export const API_URL = env.RUSTDRIVE_API_URL ?? 'http://127.0.0.1:8080';
export const PYLOROS_URL = env.RUSTDRIVE_PYLOROS_URL ?? env.RUSTDRIVE_IDENTITY__ISSUER ?? 'http://127.0.0.1:28000';
/** The fake model gateway that serve-rustdrive.sh starts (fake-gateway.ts). */
export const GATEWAY_URL = `http://127.0.0.1:${env.RUSTDRIVE_FAKE_GATEWAY_PORT ?? '8092'}`;
/** deploy/pyloros/login.sh, which prints an access token for a seeded user. */
export const LOGIN_SCRIPT = resolve('../deploy/pyloros/login.sh');

export interface DevUser {
	role: 'admin' | 'member' | 'guest';
	email: string;
	password: string;
}

/** A user seeded by seed-dev.sh; fails with the command to run when the env file lacks it. */
export function devUser(role: DevUser['role']): DevUser {
	const prefix = `RUSTDRIVE_DEV_${role.toUpperCase()}`;
	const email = env[`${prefix}_EMAIL`];
	const password = env[`${prefix}_PASSWORD`];
	if (!email || !password) {
		throw new Error(`${prefix}_EMAIL and _PASSWORD are not set: run deploy/pyloros/seed-dev.sh (reads ${ENV_FILE})`);
	}
	return { role, email, password };
}
