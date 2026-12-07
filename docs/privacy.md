# Privacy: permanent copies and erasure

This section of the privacy policy covers data that Rustdrive copies to decentralized storage, where copies cannot be deleted. Operators who publish a privacy policy should include its substance.

## What leaves the installation

| Action | Who may do it | What is sent | Readable by others? |
| --- | --- | --- | --- |
| IPFS pin | holders of `drive.storage.pin_ipfs` with write access | the version's ciphertext | No: ciphertext only |
| Arweave archive, `full` | holders of `drive.storage.arweave_upload` with write access, after a confirmed estimate | the version's ciphertext and tags naming the cipher, the key version and the segment size | No: ciphertext only |
| Arweave archive, `anchor` | the same | the SHA-256 of the plaintext, its size, MIME type and the time | The hash, size and type are public; anyone holding the same file can confirm it was anchored |
| Audit checkpoint anchor | tenant admins with `drive.admin.audit` enable it | a signed hash of the audit chain head | The hash only; no audit content |
| Site publish | holders of `drive.site.publish` with manage access, after a confirmed preview | the folder's files **in plaintext** | Yes, by design: publishing makes them public |

Encryption keys never leave Rustdrive: they are not pinned, archived, logged or sent with any copy. Plaintext reaches IPFS or Arweave only through a confirmed site publish; every other copy is ciphertext (or, for anchors, a hash).

## Erasure (right to be forgotten)

Copies on Arweave are permanent and IPFS copies may be kept by other nodes; Rustdrive cannot delete them. Rustdrive meets erasure requests for encrypted copies by **crypto-shredding**: an administrator destroys the data key (DEK) of the affected version, or every key of the tenant ([keys.md](keys.md)). Because the keys exist only inside Rustdrive, the permanent ciphertext then cannot be decrypted by Rustdrive or by anyone else. After a shred, downloads answer 410 Gone and the file's storage state reports its IPFS copies and full Arweave archives as `shredded` (anchor-only proofs are not: shredding does not remove them) ([storage/arweave.md](storage/arweave.md)).

Two cases are not covered by crypto-shredding, and users are told so before they confirm:

- **Anchor-only proofs** keep the plaintext's SHA-256, size and type on Arweave forever. They reveal nothing about the content to someone who does not have the file, but anyone who has it can prove it existed at the anchored time.
- **Sites published to Arweave** are plaintext and cannot be erased. Sites published to IPFS can be unpublished (Rustdrive unpins them and stops serving them), but copies other nodes fetched may remain.

Every archive, anchor, publish and key destruction is recorded in the tenant's audit log ([audit.md](audit.md)).
