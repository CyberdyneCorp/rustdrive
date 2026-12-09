/**
 * Phase-6 stack helpers: arlocal (mint and mine), operator credits through the admin CLI, and the
 * `sites` process serve-rustdrive.sh starts.
 */
import { execFileSync } from 'node:child_process';
import { resolve } from 'node:path';

const env = process.env;

/** arlocal from the compose `arweave` profile. */
export const ARLOCAL_URL = env.RUSTDRIVE_ARLOCAL_URL ?? 'http://127.0.0.1:21984';
/** The `sites` role's port (`sites.listen` in serve-rustdrive.sh). */
export const SITES_PORT = env.RUSTDRIVE_SITES_PORT ?? '8091';
const BIN = resolve(env.RUSTDRIVE_BIN ?? '../target/debug/rustdrive');
const DATABASE_URL = env.RUSTDRIVE_DATABASE__URL ?? 'postgres://rustdrive:rustdrive@127.0.0.1:25432/rustdrive';
/** The throwaway wallet serve-rustdrive.sh signs with; its address is the key's SHA-256. */
const WALLET_ADDRESS = 'qD5ZYn5uVZLrG3laONoq3S5kk7ONmrAe7CNOmbf8TNQ';

/** The address of `slug`'s site on the sites domain (`*.localhost` resolves to the loopback). */
export const siteUrl = (slug: string): string => `http://${slug}.sites.localhost:${SITES_PORT}/`;

async function arlocal(path: string): Promise<void> {
	const response = await fetch(`${ARLOCAL_URL}${path}`);
	if (!response.ok) throw new Error(`arlocal ${path} -> ${response.status}`);
}

/** Funds the installation wallet on arlocal, so it can pay for uploads. */
export const mint = (): Promise<void> => arlocal(`/mint/${WALLET_ADDRESS}/1000000000000000`);

/** Mines one block. */
export const mine = (): Promise<void> => arlocal('/mine');

/** The dev organization's ID (seed-dev.sh writes it to deploy/.env.local). */
function devOrg(): string {
	const org = env.RUSTDRIVE_DEV_ORG_ID;
	if (!org) throw new Error('RUSTDRIVE_DEV_ORG_ID is not set: run deploy/pyloros/seed-dev.sh');
	return org;
}

/** `rustdrive admin credits grant`: what an operator runs to fund the tenant's archives. */
export function grantCredits(winston: bigint): void {
	execFileSync(BIN, ['admin', 'credits', 'grant', '--tenant', devOrg(), '--winston', winston.toString()], {
		env: { PATH: env.PATH ?? '', HOME: env.HOME ?? '', RUSTDRIVE_DATABASE__URL: DATABASE_URL },
		encoding: 'utf8'
	});
}
