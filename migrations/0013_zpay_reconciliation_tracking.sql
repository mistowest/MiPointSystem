BEGIN;

ALTER TABLE commerce_payment_attempts
    ADD COLUMN provider_last_checked_at TIMESTAMPTZ;

CREATE INDEX commerce_payment_attempts_provider_reconciliation_idx
    ON commerce_payment_attempts (provider, provider_last_checked_at, created_at)
    WHERE provider_reference IS NOT NULL
      AND currency = 'BRL';

COMMIT;
