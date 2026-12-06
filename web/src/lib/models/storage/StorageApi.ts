import type { ArchiveEstimate, ArchiveMode, ArweaveArchive, FileStorage, IpfsPin } from './types';

/**
 * Decentralized copies of a file (ipfs-storage and arweave-storage specs). Failures reject with
 * ApiError: 404 for a file the caller cannot read, 403 without `drive.storage.pin_ipfs` /
 * `drive.storage.arweave_upload` or write access, 503 when IPFS or Arweave is off, 402
 * `insufficient_credits` (with `balance` and `required` in the body) when the tenant's credits
 * are short, 409 `confirmation_invalid` for a used, expired or mismatched token.
 *
 * The archive is two calls: `estimate` uploads nothing and returns the cost with a single-use
 * confirmation token; `archive` sends that token back. Views render the estimate as the server
 * sent it and never compute costs themselves.
 */
export interface StorageApi {
	storage(fileId: string): Promise<FileStorage>;
	/** Pins the current version's ciphertext; the pin completes in the background. */
	pin(fileId: string): Promise<IpfsPin>;
	unpin(fileId: string): Promise<IpfsPin>;
	estimate(fileId: string, mode: ArchiveMode): Promise<ArchiveEstimate>;
	archive(fileId: string, mode: ArchiveMode, confirmationToken: string): Promise<ArweaveArchive>;
}
