-- Threaded comments on files and their mentions (design D-3.5, decisions C1, C7).
CREATE TABLE comments (
    tenant_id   uuid NOT NULL,
    id          uuid NOT NULL,
    node_id     uuid NOT NULL,
    -- The thread's root; a root is its own thread. A reply to a reply is stored against the root.
    thread_id   uuid NOT NULL,
    parent_id   uuid,
    author      text NOT NULL,
    -- NULL once the comment is deleted (a deleted root keeps its place for its replies).
    body        text CHECK (char_length(body) BETWEEN 1 AND 10000),
    anchor      jsonb CHECK (anchor IS NULL OR jsonb_typeof(anchor) = 'object'),
    created_at  timestamptz NOT NULL DEFAULT now(),
    edited_at   timestamptz,
    deleted_at  timestamptz,
    resolved_by text,
    resolved_at timestamptz,
    PRIMARY KEY (tenant_id, id),
    -- The target of the thread, parent and mention keys below, so a reply or a mention cannot
    -- sit on another file than its comment.
    UNIQUE (tenant_id, node_id, id),
    FOREIGN KEY (tenant_id, node_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE,
    -- NO ACTION, not CASCADE: a root that gains a reply while it is being deleted makes the
    -- delete fail instead of silently taking the reply with it. Deleting the node still removes
    -- the whole thread in one statement through the cascade above.
    FOREIGN KEY (tenant_id, node_id, thread_id) REFERENCES comments (tenant_id, node_id, id),
    FOREIGN KEY (tenant_id, node_id, parent_id) REFERENCES comments (tenant_id, node_id, id),
    CHECK ((parent_id IS NULL) = (thread_id = id)),
    -- Threads are one level deep: a reply names the root as both thread and parent.
    CHECK (parent_id IS NULL OR parent_id = thread_id),
    CHECK ((body IS NULL) = (deleted_at IS NOT NULL)),
    CHECK ((resolved_by IS NULL) = (resolved_at IS NULL)),
    -- Only a thread is resolved, through its root.
    CHECK (resolved_at IS NULL OR parent_id IS NULL)
);

-- A file's threads, newest root first.
CREATE INDEX comments_roots_by_node ON comments (tenant_id, node_id, created_at DESC, id DESC)
    WHERE parent_id IS NULL;
-- A thread's replies, oldest first.
CREATE INDEX comments_by_thread ON comments (tenant_id, thread_id, created_at, id);

-- The users a comment mentions (at most 20, each a reader of the file when written).
CREATE TABLE comment_mentions (
    tenant_id  uuid NOT NULL,
    comment_id uuid NOT NULL,
    node_id    uuid NOT NULL,
    subject_id text NOT NULL,
    PRIMARY KEY (tenant_id, comment_id, subject_id),
    FOREIGN KEY (tenant_id, node_id, comment_id)
        REFERENCES comments (tenant_id, node_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, node_id) REFERENCES nodes (tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX comment_mentions_by_subject ON comment_mentions (tenant_id, subject_id);
