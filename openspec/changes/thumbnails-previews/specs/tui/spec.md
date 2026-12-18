## MODIFIED Requirements

### Requirement: Preview
Pressing `p` on a remote file SHALL open a preview showing text or rendered Markdown (within a size limit), the file's metadata namespaces as formatted JSON, and its annotations. PNG and JPEG files up to 8 MiB SHALL be shown inline as images, or as cell art where the terminal lacks an image protocol. Any other file that has a thumbnail SHALL show the thumbnail the same way, marked as a reduced picture. The remaining binary files, and those whose thumbnail cannot be made, SHALL show metadata and annotations only. In neither case SHALL the original be downloaded.

#### Scenario: Markdown preview
- **WHEN** the user previews a Markdown file
- **THEN** the preview SHALL render headings, lists and code blocks

#### Scenario: Image preview in a terminal without graphics
- **WHEN** the user previews a PNG under tmux
- **THEN** the image SHALL be drawn with half-block cells and its name as alternative text

#### Scenario: Large binary
- **WHEN** the user previews a ZIP archive
- **THEN** the preview SHALL show metadata and annotations only and download no content

#### Scenario: Large picture
- **WHEN** the user previews a 20 MiB PNG that has a thumbnail
- **THEN** the preview SHALL show the thumbnail, marked as reduced, and SHALL not download the original
