-- Phase 8 (tenant sharding, decision T9): an event is chained once per tenant.
--
-- `audit_log.event_seq` was unique per database. A moved tenant's audit rows are copied
-- verbatim (the entry hash covers `eventSeq`, so renumbering would break every hash and
-- anchor after it), and its numbers may equal another tenant's on the destination shard.
--
-- Duration: builds one unique index on `audit_log` under a SHARE lock, typically 5 to 15
-- seconds per 10 million entries. Reads continue; the audit writer's appends wait for the
-- build and then go on (nothing else writes the table). Row triggers do not fire on ALTER.
ALTER TABLE audit_log
    DROP CONSTRAINT audit_log_event_seq_key,
    ADD CONSTRAINT audit_log_tenant_event_seq_key UNIQUE (tenant_id, event_seq);
