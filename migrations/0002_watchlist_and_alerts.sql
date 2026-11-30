CREATE TABLE IF NOT EXISTS watched_companies (
    company_number   VARCHAR(8) PRIMARY KEY REFERENCES companies(company_number) ON DELETE CASCADE,
    node_id          INTEGER NOT NULL REFERENCES graph_nodes(node_id) ON DELETE CASCADE,
    note             TEXT,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS risk_alerts (
    alert_id         BIGSERIAL PRIMARY KEY,
    company_number   VARCHAR(8) NOT NULL REFERENCES companies(company_number) ON DELETE CASCADE,
    company_name     TEXT NOT NULL,
    severity         TEXT NOT NULL DEFAULT 'elevated',
    title            TEXT NOT NULL,
    detail           TEXT NOT NULL,
    ppr_score_100    REAL NOT NULL DEFAULT 0,
    is_read          BOOLEAN NOT NULL DEFAULT FALSE,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_risk_alerts_unread_created
    ON risk_alerts (is_read, created_at DESC);

CREATE OR REPLACE FUNCTION notify_mornoom_alert() RETURNS trigger AS $$
BEGIN
    PERFORM pg_notify(
        'mornoom_alerts',
        json_build_object(
            'alertId', NEW.alert_id,
            'companyNumber', NEW.company_number,
            'companyName', NEW.company_name,
            'severity', NEW.severity,
            'title', NEW.title,
            'detail', NEW.detail,
            'pprScore100', NEW.ppr_score_100,
            'isRead', NEW.is_read,
            'createdAt', NEW.created_at
        )::text
    );
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS trg_notify_mornoom_alert ON risk_alerts;
CREATE TRIGGER trg_notify_mornoom_alert
AFTER INSERT ON risk_alerts
FOR EACH ROW EXECUTE FUNCTION notify_mornoom_alert();