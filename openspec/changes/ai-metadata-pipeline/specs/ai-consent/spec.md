## ADDED Requirements

### Requirement: Off until the operator and the organization turn it on
AI processing SHALL be off by default. File content SHALL be sent to a model gateway only while the operator has configured and enabled one and an admin of the file's organization has consented to it. While either is missing, no file SHALL offer insights, no job SHALL be queued and no request SHALL reach the gateway.

#### Scenario: Installation without a gateway
- **WHEN** a user of an installation without a configured gateway asks for a file's insights
- **THEN** the system SHALL respond 404 with code `ai_off`, and every other feature SHALL work as before

#### Scenario: Organization that has not consented
- **WHEN** the operator has enabled the gateway and an editor of an organization without consent asks to describe a file
- **THEN** the system SHALL respond 404 with code `ai_off` and send nothing

### Requirement: Informed consent by an admin
Consent SHALL need the permission `drive.admin.ai` and the `rustdrive:admin` scope. Before consenting, the admin SHALL be shown the operator's notice: who runs the gateway, where, what it keeps, and whether the connection is encrypted. The consent SHALL record who gave it, when, and for which provider and notice. When the operator changes the provider or the notice, the consent SHALL lapse and nothing SHALL be sent until it is given again.

#### Scenario: Member tries to consent
- **WHEN** a member without `drive.admin.ai` turns AI processing on
- **THEN** the system SHALL respond 403, record the denial and change nothing

#### Scenario: Provider changes
- **WHEN** the operator points the installation at another provider
- **THEN** no organization's content SHALL be sent to it until an admin of that organization consents again

#### Scenario: Notice missing
- **WHEN** an operator enables the gateway without a notice
- **THEN** the server SHALL refuse to start and name the missing setting

### Requirement: Sending a file needs write access
Only a user with `write` on a file SHALL be able to have it described. Only the current version's content and names from the tenant's label catalog SHALL be sent. The file's name, path, owner, comments, metadata, and any identifier of the user or the organization SHALL NOT be sent.

#### Scenario: Viewer asks
- **WHEN** a viewer of a file asks to describe it
- **THEN** the system SHALL respond 403 and send nothing

#### Scenario: No access
- **WHEN** a user asks to describe a file they cannot read
- **THEN** the system SHALL respond 404, record the denial and send nothing

#### Scenario: Access lost while the file waits
- **WHEN** the user who asked loses `write` on the file before a request to the gateway
- **THEN** that request SHALL NOT be sent, and the file SHALL NOT be sent later unless somebody with `write` asks again

#### Scenario: Access cannot be decided
- **WHEN** the authorization backend does not answer just before a request to the gateway
- **THEN** nothing SHALL be sent until it confirms the access

### Requirement: Confidential files are never sent
Content of files below a confidential folder SHALL never be sent through such a file, on request or automatically. When a file with insights becomes confidential, its insights SHALL stop being readable through it at once, and SHALL be deleted when no other eligible file has the same content.

#### Scenario: Describe a confidential file
- **WHEN** the owner of a file below a confidential folder asks to describe it
- **THEN** the system SHALL respond 409 with code `ai_not_allowed` and send nothing

#### Scenario: Folder becomes confidential
- **WHEN** a folder with described files is marked confidential
- **THEN** a request for their insights SHALL answer 404 from that moment

### Requirement: Quarantined files are not sent
A file waiting for its virus scan SHALL NOT be sent, and a request for it SHALL answer 404.

#### Scenario: File-request upload
- **WHEN** a picture uploaded through a file request is still quarantined and somebody asks to describe it
- **THEN** the system SHALL respond 404 and send nothing

### Requirement: Every transfer is recorded
Before a file's content is sent, an audit entry SHALL be written with the file, the version, the person, the provider and the size. Automatic indexing MAY write one entry per batch with the number of files. Consent, its withdrawal and purges SHALL be audited. No log, event, job record, metric or error SHALL contain file text, prompts, answers or search queries.

#### Scenario: Gateway fails after the send
- **WHEN** the gateway fails after receiving a file
- **THEN** the audit log SHALL still contain the entry for that file

#### Scenario: Gateway quotes the text in an error
- **WHEN** the gateway's error message contains text of the file
- **THEN** neither the logs nor the job's recorded error SHALL contain it

### Requirement: Withdrawing consent deletes the results
When an admin withdraws consent, insights and search by meaning SHALL stop being served at once, and the organization's insights and vectors SHALL be deleted. A result that arrives afterwards SHALL be discarded. Labels that people accepted SHALL stay.

#### Scenario: Withdrawal during a request
- **WHEN** an admin withdraws consent while the gateway is processing a file
- **THEN** the answer SHALL NOT be stored

### Requirement: Limits per organization and person
The system SHALL limit how many files an organization sends per day and how many a person sends per minute, refusing more with 429 and code `ai_limit` or `rate_limited`. Results SHALL NOT count toward storage quotas. Admins SHALL see their organization's use, and operators every organization's.

#### Scenario: Daily limit reached
- **WHEN** an organization at its daily limit asks to describe another file
- **THEN** the system SHALL respond 429 with code `ai_limit` and send nothing

#### Scenario: Organization at its storage limit
- **WHEN** a file is described in an organization at its storage limit
- **THEN** the insights SHALL be stored and its usage SHALL NOT change
