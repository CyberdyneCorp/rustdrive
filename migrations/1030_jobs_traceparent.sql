-- The W3C trace context a job was enqueued in (phase 7, streams.md S13): `PgJobQueue::enqueue`
-- fills it from the current span and the worker continues that trace. Nullable, so jobs
-- enqueued outside a trace (and by older nodes) need nothing.
ALTER TABLE jobs
    ADD COLUMN traceparent text
        CHECK (traceparent ~ '^[0-9a-f]{2}-[0-9a-f]{32}-[0-9a-f]{16}-[0-9a-f]{2}$');
