import type { Schema } from '$lib/api/generated';

/** The permission that lets a user pin and unpin files on IPFS (decision C3). */
export const PIN_IPFS = 'drive.storage.pin_ipfs';
/** The permission that lets a user archive files to Arweave, a permanent upload (decision C3). */
export const ARWEAVE_UPLOAD = 'drive.storage.arweave_upload';

/** Where a file is stored: RustFS, its IPFS pins and its Arweave archives, newest first. */
export type FileStorage = Schema<'FileStorage'>;
export type IpfsPin = Schema<'IpfsPin'>;
export type PinState = Schema<'PinState'>;
export type RemotePinState = Schema<'RemotePinState'>;
export type ArweaveArchive = Schema<'ArweaveArchive'>;
export type ArchiveState = Schema<'ArchiveState'>;
/** `full` uploads the ciphertext; `anchor` only the plaintext's SHA-256, size, type and time. */
export type ArchiveMode = Schema<'ArchiveMode'>;
/** The server's estimate: cost, size, balance, permanence notice and the confirmation token. */
export type ArchiveEstimate = Schema<'ArchiveEstimate'>;

/**
 * The change-feed kinds that change a file's storage state (decision C4). A storage panel that
 * follows the feed reloads the state when one of them names its file.
 */
export const STORAGE_EVENT_KINDS: readonly string[] = [
	'ipfs.pin_requested',
	'ipfs.pinned',
	'ipfs.pin_failed',
	'ipfs.unpinned',
	'arweave.archive_requested',
	'arweave.confirmed',
	'arweave.failed'
];
