-- Persist MPT reconciliation results and fail closed until a healthy run exists.
BEGIN;

CREATE TABLE mpt_reconciliation_runs (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    wallet_projection_mismatches BIGINT NOT NULL CHECK (wallet_projection_mismatches >= 0),
    treasury_ledger_balance BIGINT NOT NULL,
    allocation_remaining_total BIGINT NOT NULL CHECK (allocation_remaining_total >= 0),
    treasury_matches BOOLEAN NOT NULL,
    healthy BOOLEAN NOT NULL,
    checked_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (healthy = (wallet_projection_mismatches = 0 AND treasury_matches))
);

CREATE TABLE mpt_reconciliation_state (
    id SMALLINT PRIMARY KEY CHECK (id = 1),
    healthy BOOLEAN NOT NULL DEFAULT false,
    last_run_id UUID REFERENCES mpt_reconciliation_runs(id),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO mpt_reconciliation_state (id, healthy) VALUES (1, false);

CREATE TRIGGER mpt_reconciliation_runs_immutable
BEFORE UPDATE OR DELETE OR TRUNCATE ON mpt_reconciliation_runs
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

CREATE TRIGGER mpt_reconciliation_state_protect_singleton
BEFORE DELETE OR TRUNCATE ON mpt_reconciliation_state
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

COMMIT;
