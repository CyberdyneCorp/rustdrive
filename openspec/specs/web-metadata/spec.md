# web-metadata Specification

## Purpose
The web app's file details: preview, a metadata panel with a schema-driven editor, drawing annotations on the preview, the comments panel, and labels and search, built in the app's MVVM structure.

## Requirements

### Requirement: File preview
The web app SHALL preview images, PDF, plain text, Markdown, audio and video files the user can read, with content streamed from the download endpoint. Markdown SHALL be rendered with raw HTML stripped. Other types SHALL show file details and a download action. User content SHALL be rendered sandboxed: no script from a file SHALL run in the app's origin.

#### Scenario: Preview a PDF
- **WHEN** a user opens a PDF they can read
- **THEN** the preview SHALL show its pages, with page navigation

#### Scenario: Markdown with script
- **WHEN** a user previews a Markdown file containing `<script>alert(1)</script>`
- **THEN** the script SHALL not run and SHALL not appear as an element in the DOM

### Requirement: Metadata panel and schema-driven editor
The preview SHALL show a metadata panel listing every namespace the user can read. For a namespace with a registered JSON Schema, the editor SHALL render a form generated from the schema, with field types, required fields, enums and validation messages. For other namespaces, it SHALL offer a JSON editor. Users without `write` SHALL see the panel read-only. A 412 or 422 from the API SHALL be shown on the form without losing the user's input.

#### Scenario: Edit a schema-backed namespace
- **WHEN** an editor opens `legal.contract`, whose schema has an enum `status`
- **THEN** the form SHALL show `status` as a select with the enum's options

#### Scenario: Concurrent edit conflict
- **WHEN** the save returns HTTP 412
- **THEN** the form SHALL keep the user's input and offer to reload the latest document

#### Scenario: Viewer sees read-only metadata
- **WHEN** a viewer opens the metadata panel
- **THEN** no field SHALL be editable and no save action SHALL be shown

### Requirement: Drawing annotations on the preview
Users with `comment` SHALL be able to create annotations by selecting text (text range), dragging a box on an image or PDF page (bbox), or marking a span on the audio or video timeline (time range). Existing annotations SHALL be drawn on the preview. Annotations made on an older version SHALL be marked as such.

#### Scenario: Box on an image
- **WHEN** a commenter drags a box on an image and saves a note
- **THEN** the annotation SHALL be stored with normalized coordinates and drawn at the same place after a reload

### Requirement: Comments panel
The preview SHALL show the file's comment threads with replies, resolve and reopen, edit and delete own comments, and mentions chosen from users who can read the file. New comments from other users SHALL appear live.

#### Scenario: Live reply
- **WHEN** another user replies to a thread the current user has open
- **THEN** the reply SHALL appear without a reload

### Requirement: Labels and search
The drive browser SHALL show labels on items, let editors attach and detach them, and offer a search box accepting the filter language with field suggestions. Query errors SHALL be shown at the reported offset. Results SHALL reuse the drive browser's list and grid views.

#### Scenario: Search with an error
- **WHEN** a user enters `label:finance AND (`
- **THEN** the search box SHALL mark the error position and show the API's message

### Requirement: Metadata screens follow MVVM
The preview, metadata editor, annotation layer, comments panel and search each SHALL have a view model tested with fake services and no DOM. Views SHALL contain no fetch calls and no business rules.

#### Scenario: Schema form view model
- **WHEN** the metadata editor view model receives a schema with a required field and the user clears it
- **THEN** the view model SHALL expose a validation error for that field and disable saving
