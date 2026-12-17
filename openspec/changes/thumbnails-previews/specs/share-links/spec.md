## MODIFIED Requirements

### Requirement: Link activity is recorded
Creating and revoking a link SHALL write `link.created` and `link.revoked` events and audit entries. Each download through a link SHALL write an audit entry with the link id, node, client IP and time. Viewing a thumbnail through a link SHALL NOT count as a download and SHALL NOT write an audit entry.

#### Scenario: Download through a link is audited
- **WHEN** an anonymous client downloads file F through a link
- **THEN** the audit log SHALL contain an entry naming the link id and F

#### Scenario: Thumbnails in a linked folder
- **WHEN** an anonymous client views ten thumbnails through a link without a download cap
- **THEN** the link's download count SHALL be unchanged and the audit log SHALL contain no download entry for them
