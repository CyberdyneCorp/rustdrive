## ADDED Requirements

### Requirement: Helm chart with one workload per role
The project SHALL provide a Helm chart that deploys each enabled role (`api`, `s3`, `dav`, `mcp`, `sites`, `worker`, `hooks`) as its own workload from the same image, each with its own replica count, resources and autoscaling settings. Roles SHALL be enabled or disabled independently.

#### Scenario: Install the reference topology
- **WHEN** the chart is installed with 3 API replicas and 2 worker replicas on a test cluster
- **THEN** all pods SHALL become ready and the end-to-end smoke test SHALL pass

#### Scenario: Disable a role
- **WHEN** the chart is installed with the `dav` role disabled
- **THEN** no `dav` workload or route SHALL be created

### Requirement: External dependencies by configuration
The chart SHALL connect to external PostgreSQL (primary and replicas), RustFS or any S3-compatible store, Pyloros, the KMS (Vault Transit or AWS KMS), IPFS Cluster and ClamAV through values. Secrets SHALL come from Kubernetes Secrets or an external secret store and SHALL NOT appear in rendered ConfigMaps.

#### Scenario: Secrets not in ConfigMaps
- **WHEN** the chart is rendered with all secret values set
- **THEN** no ConfigMap SHALL contain a password, client secret or key

### Requirement: Separate ingress for the app and sites domains
The chart SHALL create separate ingress routes for the app domain (api, s3, dav, mcp, web app) and the sites domain (sites role), and SHALL fail to render if both use the same registrable domain.

#### Scenario: Same domain rejected
- **WHEN** the chart is rendered with `app.example.com` and `sites.example.com`
- **THEN** rendering SHALL fail with an error that the sites domain must be a different registrable domain

### Requirement: Safe upgrades
Database migrations SHALL run as a pre-upgrade job that holds a migration lock. Workloads SHALL use rolling updates with readiness gating and pod disruption budgets, so an upgrade causes no client-visible 5xx under steady load.

#### Scenario: Rolling upgrade under load
- **WHEN** the chart is upgraded to a new image while the load test runs at 50% of target
- **THEN** the migration job SHALL complete before new pods start, and no request SHALL fail with a 5xx caused by the upgrade

### Requirement: Isolation of the hooks role
The chart SHALL run the `hooks` role with a non-root user, a read-only root filesystem, no service-account token, and a network policy that allows no egress and allows ingress only from the roles that call hooks.

#### Scenario: Hook pod network policy
- **WHEN** a process in a hooks pod tries to connect directly to the Postgres service
- **THEN** the connection SHALL be blocked by the network policy
