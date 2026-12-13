# comments Specification

## Purpose
Threaded discussion on files: comments and replies, edits, deletion, resolving and reopening, and mentions that notify only users who can read the file, with every change published as an event.

## Requirements

### Requirement: Threaded comments on files
A user with `comment` on a file SHALL be able to start a comment thread through `POST /v1/files/{id}/comments` with a Markdown body of at most 10,000 characters and an optional anchor of the same types as annotations. A user SHALL be able to reply to a thread by passing its `parent_id`. Replies SHALL be one level deep: a reply to a reply SHALL attach to the thread's root.

#### Scenario: Start a thread and reply
- **WHEN** user A comments on file F and user B replies to that comment
- **THEN** listing F's comments SHALL return one thread whose root is A's comment and whose reply is B's

#### Scenario: Viewer cannot comment
- **WHEN** a user with only `read` on file F posts a comment
- **THEN** the system SHALL respond with HTTP 403

### Requirement: Read comments
Users with `read` on a file SHALL be able to list its threads, newest first, with cursor pagination and a `resolved` filter. Comment bodies SHALL be returned as stored. Clients SHALL treat them as untrusted Markdown.

#### Scenario: Filter open threads
- **WHEN** a viewer lists comments with `?resolved=false`
- **THEN** only threads that are not resolved SHALL be returned

### Requirement: Edit, delete, resolve and reopen
The author of a comment SHALL be able to edit or delete it. A user with `manage` SHALL be able to delete any comment on the node. Deleting a thread root that has replies SHALL keep the replies and show the root as deleted. Any user with `comment` SHALL be able to resolve or reopen a thread.

#### Scenario: Edit own comment
- **WHEN** the author edits their comment
- **THEN** the comment SHALL show the new body and an `edited_at` time

#### Scenario: Edit someone else's comment
- **WHEN** a commenter edits a comment written by another user
- **THEN** the system SHALL respond with HTTP 403

#### Scenario: Delete a root with replies
- **WHEN** the author deletes a thread root that has two replies
- **THEN** the thread SHALL still list both replies, and the root SHALL show as deleted with no body

### Requirement: Mentions
A comment body SHALL be able to mention users of the same tenant as `@<user id>`. A mention SHALL be recorded on the comment. A mention of a user without `read` on the file SHALL be rejected with HTTP 422 naming that user, so sharing is never implied by a mention.

#### Scenario: Mention a user without access
- **WHEN** a commenter mentions a user who cannot read the file
- **THEN** the system SHALL respond with HTTP 422 and store no comment

### Requirement: Comment changes are evented
Creating, editing, deleting, resolving and reopening comments SHALL write `comment.created`, `comment.updated`, `comment.deleted`, `comment.resolved` or `comment.reopened` events naming the node, thread, comment and mentioned users, without the body.

#### Scenario: Created event with mention
- **WHEN** a comment mentioning user U is created on file F
- **THEN** the change feed SHALL contain `comment.created` for F listing U as mentioned
