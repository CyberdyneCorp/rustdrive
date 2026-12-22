## ADDED Requirements

### Requirement: Insights from the command line
`rustdrive insights <path>` SHALL print a file's insights, and with `--request` ask for them and wait. Control sequences SHALL be removed from the text printed.

#### Scenario: Not allowed
- **WHEN** a viewer runs `rustdrive insights report.txt --request`
- **THEN** the command SHALL fail with the refusal and nothing SHALL be sent

### Requirement: Operator commands for AI processing
`rustdrive admin ai` SHALL show the state of the gateway and each tenant's consent and use, check the gateway with a built-in sample, and purge the results of one tenant or all. The check SHALL NOT send any stored file.

#### Scenario: Check
- **WHEN** an operator runs `rustdrive admin ai check`
- **THEN** it SHALL report per model whether it answered, how long it took and the size of its vectors, without printing the key
