-- Append-only compliance audit trail for exported PDF/A-2u risk dossiers
CREATE TABLE IF NOT EXISTS dossier_export_audit (
    export_id           UUID PRIMARY KEY DEFAULT uuidv7(),
    company_number      VARCHAR(16) NOT NULL,
    company_name        TEXT NOT NULL,
    max_hops            SMALLINT NOT NULL CHECK (max_hops BETWEEN 1 AND 6),
    include_phoenix     BOOLEAN NOT NULL DEFAULT TRUE,
    ppr_score_100       REAL NOT NULL,
    snapshot_watermark  BIGINT NOT NULL,
    delta_seq           BIGINT NOT NULL,
    pdf_standard        TEXT NOT NULL DEFAULT 'a-2u',
    payload_sha256      CHAR(64) NOT NULL,
    pdf_sha256          CHAR(64) NOT NULL,
    pdf_size_bytes      INTEGER NOT NULL CHECK (pdf_size_bytes > 0),
    requested_by        TEXT NOT NULL DEFAULT 'local_dev',
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_dossier_export_company_time
    ON dossier_export_audit (company_number, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_dossier_export_pdf_sha256
    ON dossier_export_audit (pdf_sha256);

CREATE OR REPLACE FUNCTION prevent_dossier_audit_mutation()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'dossier_export_audit is append-only; % is not permitted', TG_OP;
END;
$$;

DROP TRIGGER IF EXISTS trg_dossier_export_audit_immutable ON dossier_export_audit;
CREATE TRIGGER trg_dossier_export_audit_immutable
    BEFORE UPDATE OR DELETE ON dossier_export_audit
    FOR EACH ROW
    EXECUTE FUNCTION prevent_dossier_audit_mutation();