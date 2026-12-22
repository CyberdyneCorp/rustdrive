-- A tenant with a row in every table a tenant move copies (phase 8, tasks 6.4 and 3.4), in
-- one transaction: the deferred keys between drives and nodes, nodes and versions, sites and
-- snapshots hold at commit. Values that must be unique per database (organization, short ID,
-- tokens, key ID, site slug) derive from the tenant ID.
--
-- Shared by the move tests (`moves_support::seed`, which creates the tenant here) and the
-- tenant-isolation sweep's two-shard stack (`crates/client/tests/tenant_isolation`), which
-- adds these rows to the tenant A its users created through the API, so the tenant copies with
-- every kind of row (the sweep probes only the API-created rows). For an existing tenant the tenant row, its keys and
-- users, and the one-per-tenant settings it already has are kept (`ON CONFLICT DO NOTHING`).
--
-- Placeholders: `{tenant}` (the tenant ID) and `{events}` (how many audited events to add).
DO $seed$
DECLARE
    t uuid := '{tenant}';
    tag text := replace(t::text, '-', '');
    d uuid := gen_random_uuid();
    root uuid := gen_random_uuid();
    folder uuid := gen_random_uuid();
    file uuid := gen_random_uuid();
    -- A node's path is the IDs from its drive's root down to it, without dashes.
    root_path text := replace(root::text, '-', '');
    folder_path text := root_path || '.' || replace(folder::text, '-', '');
    v uuid := gen_random_uuid();
    b uuid := gen_random_uuid();
    g uuid := gen_random_uuid();
    lbl uuid := gen_random_uuid();
    c1 uuid := gen_random_uuid();
    c2 uuid := gen_random_uuid();
    fr uuid := gen_random_uuid();
    mu uuid := gen_random_uuid();
    ws uuid := gen_random_uuid();
    wd uuid := gen_random_uuid();
    hc uuid := gen_random_uuid();
    hb uuid := gen_random_uuid();
    site uuid := gen_random_uuid();
    snap uuid := gen_random_uuid();
    hold uuid := gen_random_uuid();
    thumb uuid := gen_random_uuid();
    insight uuid := gen_random_uuid();
BEGIN
    INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                         locator_secret_wrapped, object_secret_wrapped)
    VALUES (t, 'org-' || tag, 'Org', tag, 'k', '\x01', '\x02', '\x03')
    ON CONFLICT DO NOTHING;
    INSERT INTO tenant_keks (tenant_id, version, wrapped, kms_key_id, state) VALUES
        (t, 1, '\x11', 'k', 'retired'), (t, 2, '\x12', 'k', 'active')
    ON CONFLICT DO NOTHING;
    INSERT INTO key_rotations (tenant_id, id, from_version, to_version, state, started_by)
    VALUES (t, gen_random_uuid(), 1, 2, 'completed', 'admin')
    ON CONFLICT DO NOTHING;
    INSERT INTO tenant_users (tenant_id, subject_id) VALUES (t, 'alice'), (t, 'bob')
    ON CONFLICT DO NOTHING;
    INSERT INTO tenant_credits (tenant_id, balance) VALUES (t, 90) ON CONFLICT DO NOTHING;
    INSERT INTO credit_ledger (tenant_id, kind, amount) VALUES (t, 'grant', 100);
    INSERT INTO credit_ledger (tenant_id, kind, amount, ref_kind, ref_id)
    VALUES (t, 'reserve', 10, 'arweave_archive', gen_random_uuid());
    INSERT INTO tenant_egress (tenant_id, allowlist, updated_by)
    VALUES (t, '{example.com}', 'admin') ON CONFLICT DO NOTHING;
    -- Quotas (migration 1300): absent on a shard seeded before it (phase-9 upgrade tests).
    IF to_regclass('public.tenant_quotas') IS NOT NULL THEN
        INSERT INTO tenant_quotas (tenant_id, plan, plan_status, plan_limit_bytes, synced_at)
        VALUES (t, 'pro', 'operator', 1099511627776, now()) ON CONFLICT DO NOTHING;
        INSERT INTO tenant_usage (tenant_id, logical_bytes, peak_bytes, reconciled_at)
        VALUES (t, 5, 5, now()) ON CONFLICT DO NOTHING;
        INSERT INTO user_usage (tenant_id, subject_id, logical_bytes, cap_bytes, cap_set_by)
        VALUES (t, 'alice', 5, 1073741824, 'admin') ON CONFLICT DO NOTHING;
        INSERT INTO usage_snapshots (tenant_id, day, logical_bytes, peak_bytes, reserved_bytes,
                                     physical_bytes, versions, plan, limit_bytes)
        VALUES (t, DATE '2026-12-13', 5, 5, 0, 5, 1, 'pro', 1099511627776) ON CONFLICT DO NOTHING;
    END IF;
    INSERT INTO groups (tenant_id, id, name, created_by) VALUES (t, g, 'team', 'alice');
    INSERT INTO group_members (tenant_id, group_id, subject_id, added_by)
    VALUES (t, g, 'bob', 'alice');
    INSERT INTO blobs (tenant_id, id, locator, object_key, size, refcount, wrapped_dek,
                       kek_version, cipher, segment_size)
    VALUES (t, b, '\x0a', 't/' || tag || '/blob', 3, 1, '\x0b', 2, 'xchacha20poly1305', 65536);

    INSERT INTO drives (tenant_id, id, kind, name, root_id, created_by, slug)
    VALUES (t, d, 'shared', 'Team', root, 'alice', 'team');
    INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth, created_by)
    VALUES (t, root, d, NULL, 'folder', 'root', root_path::ltree, 0, 'alice'),
           (t, folder, d, root, 'folder', 'docs', folder_path::ltree, 1, 'alice');
    INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth, mime_type,
                       size, current_version_id, created_by)
    VALUES (t, file, d, folder, 'file', 'a.txt', (folder_path || '.' || replace(file::text, '-', ''))::ltree, 2, 'text/plain', 3, v, 'alice');
    INSERT INTO versions (tenant_id, id, node_id, number, blob_id, size, mime_type, created_by)
    VALUES (t, v, file, 1, b, 3, 'text/plain', 'alice');
    -- Thumbnails (migration 1500): absent on a shard seeded before it. The picture is a blob of
    -- its own, without a locator; a second size records a failure.
    IF to_regclass('public.thumbnails') IS NOT NULL THEN
        INSERT INTO blobs (tenant_id, id, locator, object_key, size, refcount, wrapped_dek,
                           kek_version, cipher, segment_size)
        VALUES (t, thumb, NULL, 't/' || tag || '/thumb', 2, 1, '\x0c', 2, 'xchacha20poly1305',
                65536);
        INSERT INTO thumbnails (tenant_id, source_blob_id, size, state, blob_id, width, height,
                                reason, decoder_version, retry_at)
        VALUES (t, b, 512, 'ready', thumb, 2, 1, NULL, 1, NULL),
               (t, b, 256, 'failed', NULL, NULL, NULL, 'timeout', 1, now() + interval '1 hour');
    END IF;
    -- AI insights (migration 1600): absent on a shard seeded before it. The document is a blob of
    -- its own, without a locator.
    IF to_regclass('public.ai_insights') IS NOT NULL THEN
        INSERT INTO tenant_ai (tenant_id, provider_id, notice_sha256, consented_by, consented_at)
        VALUES (t, 'gateway', sha256('notice'), 'admin', now()) ON CONFLICT DO NOTHING;
        INSERT INTO blobs (tenant_id, id, locator, object_key, size, refcount, wrapped_dek,
                           kek_version, cipher, segment_size)
        VALUES (t, insight, NULL, 't/' || tag || '/insight', 2, 1, '\x0d', 2,
                'xchacha20poly1305', 65536);
        INSERT INTO ai_insights (tenant_id, source_blob_id, state, blob_id, pipeline_version,
                                 provider_id, models, input_tokens, output_tokens)
        VALUES (t, b, 'ready', insight, 1, 'gateway', '{chat}', 900, 80);
        INSERT INTO ai_usage (tenant_id, day, files, input_tokens, output_tokens)
        VALUES (t, DATE '2026-12-22', 1, 900, 80) ON CONFLICT DO NOTHING;
    END IF;
    -- Retention and legal hold (migration 1400): absent on a shard seeded before it. The
    -- tenant's `tenant_retention` row comes from its trigger and counts the hold.
    IF to_regclass('public.legal_holds') IS NOT NULL THEN
        INSERT INTO retention_policies (tenant_id, id, node_id, revision, trash_days,
                                        version_keep_last, effective_at, created_by)
        VALUES (t, gen_random_uuid(), NULL, 1, 60, 10, now(), 'admin'),
               (t, gen_random_uuid(), folder, 1, 365, NULL, now(), 'admin');
        INSERT INTO legal_holds (tenant_id, id, name, reason, placed_by)
        VALUES (t, hold, 'Case 7', 'litigation', 'admin');
        INSERT INTO legal_hold_targets (tenant_id, hold_id, kind, node_id, subject_id, added_by)
        VALUES (t, hold, 'file', file, NULL, 'admin'), (t, hold, 'user', NULL, 'zoe', 'admin');
    END IF;
    INSERT INTO drive_members (tenant_id, drive_id, subject_id, role, added_by)
    VALUES (t, d, 'alice', 'organizer', 'alice');
    INSERT INTO node_stars (tenant_id, subject_id, node_id) VALUES (t, 'alice', file);
    INSERT INTO permissions (tenant_id, id, node_id, subject_kind, subject_id, role, granted_by)
    VALUES (t, gen_random_uuid(), folder, 'user', 'bob', 'editor', 'alice');
    INSERT INTO share_index (tenant_id, subject_kind, subject_id, node_id, role, shared_by)
    VALUES (t, 'user', 'bob', folder, 'editor', 'alice');
    INSERT INTO share_links (tenant_id, id, drive_id, node_id, role, token_hash, created_by)
    VALUES (t, gen_random_uuid(), d, file, 'view', sha256(convert_to(tag || 'link', 'UTF8')),
            'alice');
    INSERT INTO file_requests (tenant_id, id, drive_id, folder_id, title, token_hash,
                               allowed_mime_types, created_by)
    VALUES (t, fr, d, folder, 'Drop', sha256(convert_to(tag || 'request', 'UTF8')),
            '{text/plain}', 'alice');
    INSERT INTO file_request_uploads (tenant_id, id, request_id, node_id, uploader_name, size)
    VALUES (t, gen_random_uuid(), fr, file, 'guest', 3);
    INSERT INTO metadata_schemas (tenant_id, namespace, version, schema, created_by)
    VALUES (t, 'acme.doc', 1, '{"type":"object"}', 'alice');
    INSERT INTO metadata (tenant_id, node_id, namespace, doc, schema_version, updated_by)
    VALUES (t, file, 'acme.doc', '{"a":1}', 1, 'alice');
    INSERT INTO labels (tenant_id, id, name, color, created_by)
    VALUES (t, lbl, 'urgent', '#ff0000', 'alice');
    INSERT INTO node_labels (tenant_id, node_id, label_id, added_by)
    VALUES (t, file, lbl, 'alice');
    INSERT INTO annotations (tenant_id, id, node_id, version_id, anchor, body, author)
    VALUES (t, gen_random_uuid(), file, v, '{"type":"page","page":1}', '{"text":"x"}', 'bob');
    INSERT INTO comments (tenant_id, id, node_id, thread_id, parent_id, author, body)
    VALUES (t, c1, file, c1, NULL, 'bob', 'hi');
    INSERT INTO comments (tenant_id, id, node_id, thread_id, parent_id, author, body)
    VALUES (t, c2, file, c1, c1, 'alice', 'reply');
    INSERT INTO comment_mentions (tenant_id, comment_id, node_id, subject_id)
    VALUES (t, c1, file, 'alice');
    INSERT INTO access_keys (key_id, tenant_id, subject_id, kind, label, password_hash)
    VALUES ('RDK' || translate(upper(substr(md5(tag), 1, 17)), '0189', 'WXYZ'), t, 'alice',
            'webdav', 'dav', 'hash');
    INSERT INTO bucket_aliases (tenant_id, name, node_id, created_by)
    VALUES (t, 'docs-bucket', folder, 'alice');
    INSERT INTO dav_locks (tenant_id, token, node_id, owner_id, scope, depth, expires_at)
    VALUES (t, 'urn:uuid:' || gen_random_uuid(), file, 'alice', 'exclusive', '0',
            now() + interval '1 hour');
    INSERT INTO s3_multipart_uploads (tenant_id, id, root_id, object_key, dek_wrapped,
                                      kek_version, created_by, expires_at)
    VALUES (t, mu, folder, 'big.bin', '\x21', 2, 'alice', now() + interval '1 day');
    INSERT INTO s3_multipart_parts (tenant_id, upload_id, part_number, size, etag, staging_key)
    VALUES (t, mu, 1, 3, 'etag', 't/' || tag || '/staging/1');
    INSERT INTO s3_multipart_orphans (tenant_id, staging_key)
    VALUES (t, 't/' || tag || '/staging/old');
    INSERT INTO uploads (tenant_id, id, created_by, target_kind, parent_id, name, mime_type,
                         length, staging_key, wrapped_dek, kek_version, cipher, sealed_state,
                         expires_at)
    VALUES (t, gen_random_uuid(), 'alice', 'new_file', folder, 'b.txt', 'text/plain', 10,
            't/' || tag || '/upload', '\x31', 2, 'xchacha20poly1305', '\x32',
            now() + interval '1 day');
    INSERT INTO jobs (tenant_id, id, kind, max_attempts) VALUES (t, gen_random_uuid(), 'scan', 3);
    INSERT INTO idempotency_keys (tenant_id, actor_id, key, request_hash, status, content_type,
                                  body, expires_at)
    VALUES (t, 'alice', 'k1', '\x41', 201, 'application/json', '\x7b7d',
            now() + interval '1 day');

    INSERT INTO events (tenant_id, drive_id, node_id, actor_id, kind, payload)
    VALUES (t, d, file, 'alice', 'file.created', '{"name":"a.txt"}');
    FOR i IN 1..{events} LOOP
        INSERT INTO events (tenant_id, actor_id, kind, payload, audited)
        VALUES (t, 'eve', 'authz.denied', jsonb_build_object('target', 'n-' || i), true);
    END LOOP;

    INSERT INTO webhook_subscriptions (tenant_id, id, owner_id, target_url, secret_sealed,
                                       kek_version, start_seq)
    VALUES (t, ws, 'alice', 'https://hooks.example.com/in', '\x51', 2, 0);
    INSERT INTO webhook_deliveries (tenant_id, id, subscription_id, event_seq, event_kind,
                                    generation, webhook_id, state)
    VALUES (t, wd, ws, 1, 'file.created', 0, 'msg_' || encode(sha256(convert_to(tag, 'UTF8')), 'hex'),
            'delivered');
    INSERT INTO webhook_attempts (tenant_id, delivery_id, attempt, status, response_code)
    VALUES (t, wd, 1, 'succeeded', 200);
    INSERT INTO hook_components (tenant_id, id, name, version, sha256, wit_version, size, wasm,
                                 created_by)
    VALUES (t, hc, 'scan', 1, encode(sha256('\x00'), 'hex'), '1.0', 1, '\x00', 'alice');
    INSERT INTO hook_bindings (tenant_id, id, component_id, trigger, folder_id)
    VALUES (t, hb, hc, 'pre_commit', folder);
    INSERT INTO hook_runs (tenant_id, id, binding_id, component_id, trigger, outcome)
    VALUES (t, gen_random_uuid(), hb, hc, 'pre_commit', 'accepted');
    INSERT INTO ipfs_pins (tenant_id, id, node_id, version_id, blob_id, requested_by)
    VALUES (t, gen_random_uuid(), file, v, b, 'alice');
    INSERT INTO ipfs_remote_pinning (tenant_id, endpoint, token_sealed, kek_version, updated_by)
    VALUES (t, 'https://pin.example.com', '\x61', 2, 'admin') ON CONFLICT DO NOTHING;
    INSERT INTO arweave_archives (tenant_id, id, node_id, version_id, blob_id, mode, cost,
                                  requested_by)
    VALUES (t, gen_random_uuid(), file, v, b, 'anchor', 10, 'alice');
    INSERT INTO confirmation_tokens (tenant_id, token_hash, actor, action, target, params_hash,
                                     expires_at)
    VALUES (t, sha256(convert_to(tag || 'confirm', 'UTF8')), 'alice', 'site.publish', folder,
            sha256('\x00'), now() + interval '10 minutes');
    INSERT INTO sites (tenant_id, id, folder_id, slug, target, state, current_snapshot_id,
                       published_by)
    VALUES (t, site, folder, 's' || right(tag, 12), 'rustdrive', 'published', snap, 'alice');
    INSERT INTO site_snapshots (tenant_id, id, site_id, file_count, total_bytes, created_by)
    VALUES (t, snap, site, 1, 3, 'alice');
    INSERT INTO site_snapshot_files (tenant_id, snapshot_id, path, node_id, version_id, blob_id,
                                     size, mime_type)
    VALUES (t, snap, 'index.html', file, v, b, 3, 'text/html');
    INSERT INTO rebac_backfill_progress (tenant_id, step, done) VALUES (t, 'nodes', true)
    ON CONFLICT DO NOTHING;
    INSERT INTO audit_anchoring (tenant_id, enabled) VALUES (t, true) ON CONFLICT DO NOTHING;
    INSERT INTO audit_anchors (tenant_id, checkpoint_seq) VALUES (t, 5) ON CONFLICT DO NOTHING;
    INSERT INTO audit_verify_progress (tenant_id, status) VALUES (t, 'ok')
    ON CONFLICT DO NOTHING;
    INSERT INTO relationship_outbox (tenant_id, payload, state, delivered_at, objects)
    VALUES (t, '{}', 'delivered', now(), '{drive:x}');
    -- A backlog nothing delivers without a graph: it moves with the tenant, in this order.
    INSERT INTO relationship_outbox (tenant_id, payload, objects)
    VALUES (t, '{"n": 1}', '{node:a}'), (t, '{"n": 2}', '{node:a}');
    INSERT INTO blob_orphan_sightings (tenant_id, object_key, first_seen_at, last_seen_at)
    VALUES (t, 't/' || tag || '/stray', now(), now());
END
$seed$;
