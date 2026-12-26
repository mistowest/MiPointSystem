-- Strengthen the initial ledger schema before any financial API is introduced.
-- This migration intentionally refuses to discard legacy projected balances.
BEGIN;

-- Normalize and harden external platform identities.
UPDATE platform_identities
SET platform = lower(platform);

UPDATE platform_identities
SET status = 'pending'
WHERE status = 'active' AND verified_at IS NULL;

ALTER TABLE platform_identities
    ALTER COLUMN status SET DEFAULT 'pending',
    ADD CONSTRAINT platform_identities_platform_lowercase
        CHECK (platform = lower(platform)),
    ADD CONSTRAINT platform_identities_active_requires_verification
        CHECK (status <> 'active' OR verified_at IS NOT NULL);

-- Give each wallet exactly one liability account per provenance bucket.
ALTER TABLE ledger_accounts
    ADD COLUMN bucket TEXT,
    ADD CONSTRAINT ledger_accounts_bucket_valid
        CHECK (bucket IS NULL OR bucket IN ('purchased', 'earned', 'promotional')),
    ADD CONSTRAINT ledger_accounts_wallet_bucket_consistent
        CHECK (
            (owner_wallet_id IS NULL AND bucket IS NULL)
            OR
            (owner_wallet_id IS NOT NULL AND account_type = 'liability' AND bucket IS NOT NULL)
        ),
    ADD CONSTRAINT ledger_accounts_id_wallet_bucket_unique
        UNIQUE (id, owner_wallet_id, bucket);

CREATE UNIQUE INDEX uq_ledger_accounts_wallet_bucket
    ON ledger_accounts(owner_wallet_id, bucket)
    WHERE owner_wallet_id IS NOT NULL;

-- The old wide projection is not linked to ledger accounts. It must be empty
-- at this stage; fail rather than silently discard any balance data.
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM wallet_balances) THEN
        RAISE EXCEPTION
            'wallet_balances contains data; migrate and reconcile it before applying ledger hardening';
    END IF;
END
$$;

DROP TABLE wallet_balances;

CREATE TABLE wallet_balances (
    wallet_id UUID NOT NULL REFERENCES wallets(id),
    bucket TEXT NOT NULL CHECK (bucket IN ('purchased', 'earned', 'promotional')),
    account_id UUID NOT NULL UNIQUE,
    balance BIGINT NOT NULL DEFAULT 0 CHECK (balance >= 0),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (wallet_id, bucket),
    CONSTRAINT wallet_balances_account_matches_wallet_bucket
        FOREIGN KEY (account_id, wallet_id, bucket)
        REFERENCES ledger_accounts(id, owner_wallet_id, bucket)
);

-- Idempotency is scoped to an integration, not globally to an arbitrary key.
ALTER TABLE ledger_transactions
    ADD COLUMN idempotency_scope TEXT NOT NULL DEFAULT 'system',
    ADD COLUMN request_hash BYTEA,
    ADD COLUMN external_provider TEXT,
    ADD COLUMN external_payment_id TEXT,
    ADD COLUMN db_txid xid8 NOT NULL DEFAULT pg_current_xact_id();

UPDATE ledger_transactions
SET request_hash = digest(convert_to('legacy:' || id::text, 'UTF8'), 'sha256')
WHERE request_hash IS NULL;

ALTER TABLE ledger_transactions
    ALTER COLUMN idempotency_key SET NOT NULL,
    ALTER COLUMN request_hash SET NOT NULL,
    ADD CONSTRAINT ledger_transactions_idempotency_key_nonempty
        CHECK (length(btrim(idempotency_key)) > 0),
    ADD CONSTRAINT ledger_transactions_idempotency_scope_nonempty
        CHECK (length(btrim(idempotency_scope)) > 0),
    ADD CONSTRAINT ledger_transactions_request_hash_sha256
        CHECK (octet_length(request_hash) = 32),
    ADD CONSTRAINT ledger_transactions_external_payment_pair
        CHECK (
            (external_provider IS NULL AND external_payment_id IS NULL)
            OR
            (external_provider IS NOT NULL AND external_payment_id IS NOT NULL)
        );

ALTER TABLE ledger_transactions
    ALTER COLUMN idempotency_scope DROP DEFAULT,
    DROP CONSTRAINT ledger_transactions_idempotency_key_key;

CREATE UNIQUE INDEX uq_ledger_transactions_scope_key
    ON ledger_transactions(idempotency_scope, idempotency_key);

CREATE UNIQUE INDEX uq_ledger_transactions_external_payment
    ON ledger_transactions(external_provider, external_payment_id)
    WHERE external_provider IS NOT NULL AND external_payment_id IS NOT NULL;

-- Canonical system accounts. All ledger amounts are denominated in integer MPT.
INSERT INTO ledger_accounts (code, name, account_type)
VALUES
    ('SYS_MPT_ISSUANCE', 'MPT issuance control', 'equity'),
    ('SYS_REWARD_EXPENSE', 'Reward issuance expense', 'expense'),
    ('SYS_PROMO_EXPENSE', 'Promotional issuance expense', 'expense'),
    ('SYS_MPT_REDEMPTION', 'MPT redemption', 'income')
ON CONFLICT (code) DO NOTHING;

-- Every transaction must contain at least two postings whose signed sum is zero.
CREATE FUNCTION ledger_assert_transaction_balanced()
RETURNS trigger
LANGUAGE plpgsql
AS $$
DECLARE
    target_transaction_id UUID;
    posting_count BIGINT;
    posting_total NUMERIC;
BEGIN
    IF TG_TABLE_NAME = 'ledger_transactions' THEN
        target_transaction_id := NEW.id;
    ELSE
        target_transaction_id := NEW.transaction_id;
    END IF;

    SELECT count(*), COALESCE(sum(amount::numeric), 0)
      INTO posting_count, posting_total
      FROM ledger_postings
     WHERE transaction_id = target_transaction_id;

    IF posting_count < 2 OR posting_total <> 0 THEN
        RAISE EXCEPTION
            'ledger transaction % is unbalanced: % postings, total %',
            target_transaction_id, posting_count, posting_total
            USING ERRCODE = '23514';
    END IF;

    RETURN NULL;
END;
$$;

CREATE CONSTRAINT TRIGGER ledger_transaction_must_balance
AFTER INSERT ON ledger_transactions
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW
EXECUTE FUNCTION ledger_assert_transaction_balanced();

CREATE CONSTRAINT TRIGGER ledger_postings_must_balance
AFTER INSERT ON ledger_postings
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW
EXECUTE FUNCTION ledger_assert_transaction_balanced();

-- A posting can only be attached in the same database transaction that
-- created its parent ledger transaction. This seals the transaction at commit.
CREATE FUNCTION ledger_reject_late_posting()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF NOT EXISTS (
        SELECT 1
          FROM ledger_transactions
         WHERE id = NEW.transaction_id
           AND db_txid = pg_current_xact_id()
    ) THEN
        RAISE EXCEPTION 'cannot append postings to a sealed ledger transaction'
            USING ERRCODE = '55000';
    END IF;

    RETURN NEW;
END;
$$;

CREATE TRIGGER ledger_posting_seal
BEFORE INSERT ON ledger_postings
FOR EACH ROW
EXECUTE FUNCTION ledger_reject_late_posting();

-- Confirmed ledger history is append-only. Corrections require compensating entries.
CREATE FUNCTION ledger_reject_mutation()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'ledger records are immutable; use a compensating transaction'
        USING ERRCODE = '55000';
END;
$$;

CREATE TRIGGER ledger_transactions_immutable
BEFORE UPDATE OR DELETE OR TRUNCATE ON ledger_transactions
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

CREATE TRIGGER ledger_postings_immutable
BEFORE UPDATE OR DELETE OR TRUNCATE ON ledger_postings
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

COMMIT;
