-- S3 multipart uploads (design D-4a.2, decision C9 of D-4a.6). Parts arrive in any order, on
-- any node, and can be resent: each is encrypted on arrival under the upload's random DEK and
-- staged as its own object. CompleteMultipartUpload streams the parts in order through an
-- internal resumable session; abort and the `s3.multipart_expiry` sweep delete staged parts.
CREATE TABLE s3_multipart_uploads (
    tenant_id   uuid NOT NULL REFERENCES tenants (id),
    -- The S3 UploadId.
    id          uuid NOT NULL,
    -- Where the object goes: the bucket's root folder and the key below it.
    root_id     uuid NOT NULL,
    object_key  text NOT NULL CHECK (octet_length(object_key) BETWEEN 1 AND 1024),
    -- The upload's random DEK, wrapped by the tenant KEK.
    dek_wrapped bytea NOT NULL,
    kek_version integer NOT NULL,
    mime_type   text,
    -- x-amz-meta-* and tagging sent at creation, applied at completion.
    metadata    jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(metadata) = 'object'),
    created_by  text NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    expires_at  timestamptz NOT NULL,
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, root_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE
);

-- ListMultipartUploads of one bucket, by key; and the expiry sweep across tenants.
CREATE INDEX s3_multipart_uploads_by_key ON s3_multipart_uploads (tenant_id, root_id, object_key);
CREATE INDEX s3_multipart_uploads_expiry ON s3_multipart_uploads (expires_at);

CREATE TABLE s3_multipart_parts (
    tenant_id   uuid NOT NULL,
    upload_id   uuid NOT NULL,
    part_number integer NOT NULL CHECK (part_number BETWEEN 1 AND 10000),
    -- Plaintext size of the part.
    size        bigint NOT NULL CHECK (size >= 0),
    etag        text NOT NULL,
    -- The staged ciphertext object; a resent part replaces the row and its object.
    staging_key text NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, upload_id, part_number),
    FOREIGN KEY (tenant_id, upload_id) REFERENCES s3_multipart_uploads (tenant_id, id)
        ON DELETE CASCADE
);
