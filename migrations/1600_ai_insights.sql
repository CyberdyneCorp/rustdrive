-- AI insights (change `ai-metadata-pipeline`, decisions AI2, AI8, AI10, AI15, AI17 and AI20):
-- who agreed to sending files to the model gateway, what is known about the insights of a
-- content, and how much was sent.
--
--   tenant_ai    the organization's consent: who gave it, when, and for which provider and
--                notice (the hash of its text). No row: never given. A withdrawn consent keeps
--                its row. The row is also the lock that orders a result being stored (FOR
--                SHARE) and a withdrawal (its UPDATE).
--   ai_insights  one row per source blob:
--     ready      the summary, text and label suggestions are the JSON document in blob
--                `blob_id`, an ordinary row of `blobs` with its own object, a random key and
--                no locator.
--     refused    the file's own fault: not tried again until a pipeline newer than
--                `pipeline_version`.
--     failed     not the file's fault, or an unusable answer: may be asked for again from
--                `retry_at`.
--     waiting    the gateway was down, busy or refused the key: `ai.sweep` queues it again
--                from `retry_at`, through the file and for the person it was asked for, which
--                the audit entry of the next transfer names.
--   ai_usage     files asked for and tokens used, per UTC day.
--
-- No table holds a file's text, name, a prompt or an answer. Insights being made are an
-- `ai.process` job, not a row. Copies, restored versions and identical uploads share their
-- blob, so they share its row.
--
-- No foreign key cascades: whatever deletes a blob drops its insights first, in the same
-- transaction, or fails loudly. The file a waiting row names has no foreign key: it may be
-- deleted meanwhile, and the sweep then finds the row without a file.
--
-- All three are tenant rows on the tenant's shard: the move manifest copies them after `blobs`
-- (rule `Copy`, purge `Rows`), so an online move publishes them and gets 1202's tracking
-- trigger on each, and the replication role may read them (1204). The document's object does
-- not move: shards share the bucket.
--
-- Duration: three empty tables; milliseconds. The foreign keys take a SHARE ROW EXCLUSIVE lock
-- on `tenants` and `blobs`, which blocks their writes until the migration commits; a lock not
-- granted within 10 s fails it (run it again).
SET LOCAL lock_timeout = '10s';

CREATE TABLE tenant_ai (
    tenant_id     uuid PRIMARY KEY REFERENCES tenants (id),
    -- `ai.provider_id` and the SHA-256 of `ai.provider_notice` when the consent was given.
    provider_id   text NOT NULL CHECK (provider_id ~ '^[a-z0-9][a-z0-9_.-]{0,63}$'),
    notice_sha256 bytea NOT NULL CHECK (octet_length(notice_sha256) = 32),
    consented_by  text NOT NULL CHECK (length(consented_by) >= 1),
    consented_at  timestamptz NOT NULL,
    withdrawn_by  text CHECK (length(withdrawn_by) >= 1),
    withdrawn_at  timestamptz,
    -- Since when the operator's provider or notice is another one, as `ai.sweep` found it.
    lapsed_at     timestamptz,
    CHECK ((withdrawn_at IS NULL) = (withdrawn_by IS NULL))
);

CREATE TABLE ai_insights (
    tenant_id        uuid NOT NULL REFERENCES tenants (id),
    source_blob_id   uuid NOT NULL,
    state            text NOT NULL CHECK (state IN ('ready', 'refused', 'failed', 'waiting')),
    reason           text,
    blob_id          uuid,
    -- The version of the prompts, parsers and limits that recorded the row.
    pipeline_version integer NOT NULL CHECK (pipeline_version >= 1),
    provider_id      text NOT NULL CHECK (provider_id ~ '^[a-z0-9][a-z0-9_.-]{0,63}$'),
    -- The models that answered; none when nothing was sent.
    models           text[] NOT NULL DEFAULT '{}',
    -- The insights are based on the beginning of the file only.
    truncated        boolean NOT NULL DEFAULT false,
    input_tokens     bigint NOT NULL DEFAULT 0 CHECK (input_tokens >= 0),
    output_tokens    bigint NOT NULL DEFAULT 0 CHECK (output_tokens >= 0),
    retry_at         timestamptz,
    -- What a waiting row is asked for again with.
    node_id          uuid,
    version_id       uuid,
    requested_by     text CHECK (length(requested_by) >= 1),
    created_at       timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, source_blob_id),
    FOREIGN KEY (tenant_id, source_blob_id) REFERENCES blobs (tenant_id, id),
    FOREIGN KEY (tenant_id, blob_id) REFERENCES blobs (tenant_id, id),
    CHECK ((state = 'ready') = (blob_id IS NOT NULL)),
    CHECK ((state = 'ready') = (reason IS NULL)),
    CHECK (state <> 'ready' OR cardinality(models) > 0),
    CHECK (state = 'ready' OR NOT truncated),
    CHECK ((state IN ('failed', 'waiting')) = (retry_at IS NOT NULL)),
    CHECK (state <> 'refused' OR reason IN ('unsupported', 'damaged', 'too_large', 'no_text',
                                            'memory', 'crashed')),
    CHECK (state <> 'failed' OR reason IN ('timeout', 'bad_answer', 'error')),
    CHECK (state <> 'waiting' OR reason IN ('gateway_down', 'gateway_busy', 'gateway_refused')),
    CHECK ((state = 'waiting') = (node_id IS NOT NULL)),
    CHECK ((state = 'waiting') = (version_id IS NOT NULL)),
    CHECK ((state = 'waiting') = (requested_by IS NOT NULL)),
    CHECK (blob_id IS DISTINCT FROM source_blob_id)
);

-- The key behind the foreign key to the document: deleting a blob row (GC) looks it up here.
CREATE UNIQUE INDEX ai_insights_by_blob ON ai_insights (tenant_id, blob_id)
    WHERE blob_id IS NOT NULL;
-- The sweep's next work, whoever the tenant is.
CREATE INDEX ai_insights_waiting ON ai_insights (retry_at) WHERE state = 'waiting';

CREATE TABLE ai_usage (
    tenant_id     uuid NOT NULL REFERENCES tenants (id),
    day           date NOT NULL,
    -- Files asked for, held against `ai.daily_files_per_tenant`.
    files         bigint NOT NULL DEFAULT 0 CHECK (files >= 0),
    input_tokens  bigint NOT NULL DEFAULT 0 CHECK (input_tokens >= 0),
    output_tokens bigint NOT NULL DEFAULT 0 CHECK (output_tokens >= 0),
    PRIMARY KEY (tenant_id, day)
);

-- 1202's tracking trigger on the new published tables (their primary keys, tenant first).
CREATE TRIGGER rustdrive_move_track_applied AFTER INSERT OR UPDATE OR DELETE ON tenant_ai
    FOR EACH ROW EXECUTE FUNCTION rustdrive_move_track_applied('tenant_id', 'tenant_id');
CREATE TRIGGER rustdrive_move_track_applied AFTER INSERT OR UPDATE OR DELETE ON ai_insights
    FOR EACH ROW EXECUTE FUNCTION rustdrive_move_track_applied(
        'tenant_id', 'tenant_id', 'source_blob_id');
CREATE TRIGGER rustdrive_move_track_applied AFTER INSERT OR UPDATE OR DELETE ON ai_usage
    FOR EACH ROW EXECUTE FUNCTION rustdrive_move_track_applied('tenant_id', 'tenant_id', 'day');
ALTER TABLE tenant_ai ENABLE REPLICA TRIGGER rustdrive_move_track_applied;
ALTER TABLE ai_insights ENABLE REPLICA TRIGGER rustdrive_move_track_applied;
ALTER TABLE ai_usage ENABLE REPLICA TRIGGER rustdrive_move_track_applied;

-- The replication role reads the new published tables too (a no-op without the role).
SELECT rustdrive_grant_replication();
