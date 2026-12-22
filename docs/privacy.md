# Privacy: permanent copies and erasure

This section of the privacy policy covers data that leaves a Rustdrive installation: copies on decentralized storage, which cannot be deleted, and files sent to a model gateway to be described. Operators who publish a privacy policy should include its substance.

## What leaves the installation

| Action | Who may do it | What is sent | Readable by others? |
| --- | --- | --- | --- |
| IPFS pin | holders of `drive.storage.pin_ipfs` with write access | the version's ciphertext | No: ciphertext only |
| Arweave archive, `full` | holders of `drive.storage.arweave_upload` with write access, after a confirmed estimate | the version's ciphertext and tags naming the cipher, the key version and the segment size | No: ciphertext only |
| Arweave archive, `anchor` | the same | the SHA-256 of the plaintext, its size, MIME type and the time | The hash, size and type are public; anyone holding the same file can confirm it was anchored |
| Audit checkpoint anchor | tenant admins with `drive.admin.audit` enable it | a signed hash of the audit chain head | The hash only; no audit content |
| AI insights ([ai.md](ai.md)) | anyone with write access to the file, once the operator turned the feature on and an administrator with `drive.admin.ai` consented for the organization | the file's text, or its picture redrawn without metadata, **unencrypted**, and the names of up to 200 labels; never the file's name, its path or who asks | The gateway's operator receives it. What they keep is their promise, quoted in the notice the administrator reads |
| Site publish | holders of `drive.site.publish` with manage access, after a confirmed preview | the folder's files **in plaintext** | Yes, by design: publishing makes them public |

Encryption keys never leave Rustdrive: they are not pinned, archived, logged or sent with any copy. Plaintext reaches IPFS or Arweave only through a confirmed site publish, and a model gateway only as described in the table; every other copy is ciphertext (or, for anchors, a hash).

## Erasure (right to be forgotten)

Copies on Arweave are permanent and IPFS copies may be kept by other nodes; Rustdrive cannot delete them. Rustdrive meets erasure requests for encrypted copies by **crypto-shredding**: an administrator destroys the data key (DEK) of the affected version, or every key of the tenant ([keys.md](keys.md)). Because the keys exist only inside Rustdrive, the permanent ciphertext then cannot be decrypted by Rustdrive or by anyone else. After a shred, downloads answer 410 Gone and the file's storage state reports its IPFS copies and full Arweave archives as `shredded` (anchor-only proofs are not: shredding does not remove them) ([storage/arweave.md](storage/arweave.md)).

These cases are not covered by crypto-shredding, and users are told so before they confirm:

- **Anchor-only proofs** keep the plaintext's SHA-256, size and type on Arweave forever. They reveal nothing about the content to someone who does not have the file, but anyone who has it can prove it existed at the anchored time.
- **Sites published to Arweave** are plaintext and cannot be erased. Sites published to IPFS can be unpublished (Rustdrive unpins them and stops serving them), but copies other nodes fetched may remain.
- **Files sent to a model gateway** were readable there. Shredding, deleting or withdrawing the consent ends the insights that Rustdrive keeps and stops further sending, but does not reach the gateway. The audit log says which files were sent, when, to whom and at whose request (`ai.content_sent`), so an erasure request can be passed on to the gateway's operator.

### Erasure against preservation

A request to erase personal data can meet content that a [legal hold](retention.md) keeps. Rustdrive does not decide which duty prevails. That depends on the case and on the law that applies, and nothing here is legal advice: ask whoever advises the organization.

What the software does is fixed, so that a decision is always a person's:

1. **Preservation wins by default.** Deleting or shredding held content answers 409 `retained` and changes nothing. The answer does not say that there is a hold, so the person who handles the request may have to ask someone with the permission `drive.admin.legal_hold`.
2. **A person decides.** If erasure prevails, someone with that permission lifts the hold with a reason, which stays in the audit log with their name. Then the content can be deleted or shredded at once: the 7 days that automatic deletion waits after a release do not bind a person.
3. **Other content is not affected.** Lifting a hold frees everything only it covered. To erase one file and keep the rest, place a new hold on the rest before lifting the old one.

Thumbnails are derived copies of image files, encrypted like them ([thumbnails.md](thumbnails.md#encryption-and-lifetime)). Shredding a file's content makes its thumbnail unreadable in the same transaction, and deleting the content for good deletes the thumbnail with it. They never leave the installation. An operator can delete every thumbnail of a tenant, or of all tenants, with `rustdrive admin thumbnails purge`; the files stay, and the thumbnails are made again when someone next looks.

AI insights (a summary, the text found in a picture, suggested labels) are derived copies too, encrypted like the file. Shredding a file's content makes them unreadable in the same transaction. They are deleted with the content, when somebody with write access deletes them, within about a minute after the organization withdraws its consent, and within the hour once the file is below a confidential folder, where nobody can read them from the first moment ([ai.md](ai.md#storage-and-lifetime)). An operator can delete those of a tenant, or of all, with `rustdrive admin ai purge`.

Deleted content can remain in backups of the database and of the object store until those expire. Shredding makes the stored objects unreadable, but a database backup from before it still holds the wrapped keys, so keep backups no longer than needed.

Every archive, anchor, publish, file sent to a model gateway and key destruction is recorded in the tenant's audit log ([audit.md](audit.md)).
