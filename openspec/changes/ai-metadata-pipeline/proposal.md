# Proposal

Backlog item "AI metadata pipeline" ([ROADMAP.md](../../../ROADMAP.md#backlog-not-scheduled)). A product change after phase 9, like `thumbnails-previews` and `retention-legal-hold-worm`: no new phase row. It builds on phase 1's encryption and job queue, phase 3's labels and search, the sandbox and derived-copy rules of thumbnails, and the deletion-path register of legal holds.

**Status: accepted.** The owner accepted every recommended answer on 22 December 2026 ([Owner decisions](design.md#owner-decisions)).

## Why

Rustdrive finds a file by its name, type, dates, labels and metadata, never by what it says. A scanned invoice called `IMG_2041.jpg` can only be found by opening pictures one by one. A language model can transcribe it, sum it up and suggest labels, and later find it by meaning. The price is that **a file's plaintext leaves Rustdrive** for a model gateway, and that what comes back reveals the content again. Most of this proposal is about those two facts.

## What Changes

**Release 1: insights on request**

- A person presses **Describe** on a text file or picture and gets a short summary, the text found in the picture (OCR) and suggested labels.
- Nothing is sent by itself: one press, one file. A suggested label is attached only when a person accepts it.
- Off by default. An operator configures an OpenAI-compatible endpoint, then each organization's admin turns it on after reading where files go. Files in confidential folders are never sent.
- Results are encrypted with the tenant's keys, shown only to people who may read the file, and destroyed with the content.
- Every file sent is recorded in the audit log.

**Release 2: documents.** The same for PDF files with a text layer and Word, Excel and PowerPoint files, parsed in the WebAssembly sandbox, after a check on real documents.

**Release 3: search by meaning.** The text of files in chosen shared drives is indexed automatically, old files included, with embeddings in PostgreSQL (pgvector). It needs its own consent, because it sends many files without anyone pressing a button and stores vectors that Rustdrive cannot encrypt.

Each release is useful alone, and each later one has its own go or no-go.

## Non-goals

- A chat with your files, translation, or a model that acts: it gets no tools and changes nothing.
- Attaching labels, renaming, moving or sharing without a person.
- Audio, video, archives, e-mail files, source-code analysis; SVG and HEIC; old binary Office formats (`.doc`, `.xls`, `.ppt`).
- Scanned PDFs, until PDF rendering is approved (thumbnails task group 7).
- Keyword search in the text of files: it needs a word index in plain text (design AI8).
- Recognizing or naming people in pictures.
- Running a model inside Rustdrive, or falling back to a public AI service.
- Insights on share links, or through S3, WebDAV, MCP, the change feed or webhooks.
- Insights on old versions; edited summaries.

## Capabilities

### New Capabilities

- `ai-consent`: who turns the feature on, what may be sent, confidential and quarantined files, records, withdrawal, limits.
- `ai-insights`: producing, checking, storing, serving and destroying summaries, text and label suggestions.
- `semantic-search` (release 3): indexing, permissions, model changes, installations without pgvector.
- `web-ai-insights`: the insights panel, the consent screen, accessibility.

### Modified Capabilities

- `cli`: commands for users and operators (added requirement).
- `tui`: the summary in the preview (added requirement).

No existing requirement changes. The shredding rules for insights are in `ai-insights` rather than in `blob-encryption`, whose shredding requirement the open change `retention-legal-hold-worm` already modifies.

## Impact

- New adapter `crates/adapters/ai-gateway`. Release 1 reuses the thumbnail decoder for a larger picture; release 2 adds a second WebAssembly guest.
- `crates/application`: ports `ModelGateway`, `InsightRepo`, `AiConsentRepo`, later `TextExtractor` and `SemanticIndex`; `usecases/ai/**`; `content/accounting.rs`; key shredding and blob GC.
- Shard migrations `1600` to `1609` (release 1) and `1610` to `1619` (release 3); the move manifest; `scripts/deletion_paths.toml`.
- REST, OpenAPI, client, web, TUI, CLI; metrics contract and dashboard.
- Release 3: a PostgreSQL image with pgvector for the sample deployments and CI. PostgreSQL without it keeps working, without this search.
- Docs: `docs/ai.md` (new), privacy, keys, retention, quotas, authorization, operations, `docs/api/`, `docs/ops/{coolify,gc,upgrades}.md`, architecture (D8 says plaintext leaves only on a publish), ROADMAP.
- No change to uploads, downloads or any installation that does not turn it on.
