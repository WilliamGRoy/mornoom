CREATE TABLE IF NOT EXISTS stream_checkpoints (
    stream_name       TEXT PRIMARY KEY,
    last_timepoint    BIGINT,
    events_processed  BIGINT NOT NULL DEFAULT 0,
    last_status       TEXT NOT NULL DEFAULT 'idle',
    last_error        TEXT,
    last_event_at     TIMESTAMPTZ,
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);