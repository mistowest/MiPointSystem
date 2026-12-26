-- Finite, ledger-backed MPT allocations for the Rewards subsystem.
-- BRL funding and conversion remain in the Rewards Treasury domain; this
-- Core-side table records only authorized integer-MPT capacity.
BEGIN;

INSERT INTO ledger_accounts (code, name, account_type)
VALUES
    ('SYS_REWARD_TREASURY', 'Funded MPT reward treasury', 'liability'),
    ('SYS_REWARD_FUNDING', 'Reward treasury funding control', 'equity')
ON CONFLICT (code) DO NOTHING;

CREATE TABLE reward_mpt_allocations (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    source_type TEXT NOT NULL
        CHECK (source_type IN ('sales_share', 'extraordinary')),
    source_reference TEXT NOT NULL
        CHECK (length(btrim(source_reference)) > 0),
    allocated_amount BIGINT NOT NULL CHECK (allocated_amount > 0),
    remaining_amount BIGINT NOT NULL CHECK (remaining_amount >= 0),
    consumed_amount BIGINT NOT NULL DEFAULT 0 CHECK (consumed_amount >= 0),
    idempotency_scope TEXT NOT NULL CHECK (length(btrim(idempotency_scope)) > 0),
    idempotency_key TEXT NOT NULL CHECK (length(btrim(idempotency_key)) > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT reward_mpt_allocations_amounts_reconcile
        CHECK (remaining_amount + consumed_amount = allocated_amount),
    CONSTRAINT reward_mpt_allocations_source_unique
        UNIQUE (source_type, source_reference),
    CONSTRAINT reward_mpt_allocations_idempotency_unique
        UNIQUE (idempotency_scope, idempotency_key)
);

CREATE INDEX idx_reward_mpt_allocations_available
    ON reward_mpt_allocations(created_at, id)
    WHERE remaining_amount > 0;

CREATE TABLE reward_mpt_allocation_movements (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    allocation_id UUID NOT NULL REFERENCES reward_mpt_allocations(id),
    ledger_transaction_id UUID NOT NULL UNIQUE REFERENCES ledger_transactions(id),
    movement_type TEXT NOT NULL CHECK (movement_type IN ('funding', 'grant')),
    amount BIGINT NOT NULL CHECK (amount > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (allocation_id, movement_type, ledger_transaction_id)
);

CREATE INDEX idx_reward_mpt_movements_allocation
    ON reward_mpt_allocation_movements(allocation_id, created_at, id);

-- Allocation source and original amount are immutable. Only the two counters
-- may change, and their relationship is enforced by a CHECK constraint.
CREATE FUNCTION reward_protect_allocation_identity()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'reward allocations cannot be deleted'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.id IS DISTINCT FROM OLD.id
       OR NEW.source_type IS DISTINCT FROM OLD.source_type
       OR NEW.source_reference IS DISTINCT FROM OLD.source_reference
       OR NEW.allocated_amount IS DISTINCT FROM OLD.allocated_amount
       OR NEW.idempotency_scope IS DISTINCT FROM OLD.idempotency_scope
       OR NEW.idempotency_key IS DISTINCT FROM OLD.idempotency_key
       OR NEW.created_at IS DISTINCT FROM OLD.created_at THEN
        RAISE EXCEPTION 'reward allocation identity and funding amount are immutable'
            USING ERRCODE = '55000';
    END IF;

    RETURN NEW;
END;
$$;

CREATE TRIGGER reward_allocations_protect_identity
BEFORE UPDATE OR DELETE ON reward_mpt_allocations
FOR EACH ROW
EXECUTE FUNCTION reward_protect_allocation_identity();

CREATE TRIGGER reward_allocation_movements_immutable
BEFORE UPDATE OR DELETE OR TRUNCATE ON reward_mpt_allocation_movements
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

-- Every funding movement must credit the treasury liability; every grant must
-- debit it. This ties the operational allocation record to the MPT ledger.
CREATE FUNCTION reward_assert_movement_ledger()
RETURNS trigger
LANGUAGE plpgsql
AS $reward_movement$
DECLARE
    posting_count BIGINT;
    treasury_count BIGINT;
    counter_count BIGINT;
    treasury_delta NUMERIC;
    counter_delta NUMERIC;
BEGIN
    SELECT
        count(*),
        count(*) FILTER (WHERE la.code = 'SYS_REWARD_TREASURY'),
        count(*) FILTER (
            WHERE (
                NEW.movement_type = 'funding'
                AND la.code = 'SYS_REWARD_FUNDING'
            ) OR (
                NEW.movement_type = 'grant'
                AND la.account_type = 'liability'
                AND la.owner_wallet_id IS NOT NULL
                AND la.bucket = 'earned'
            )
        ),
        COALESCE(sum(
            CASE
                WHEN NEW.movement_type = 'funding' THEN -lp.amount::numeric
                ELSE lp.amount::numeric
            END
        ) FILTER (WHERE la.code = 'SYS_REWARD_TREASURY'), 0),
        COALESCE(sum(lp.amount::numeric) FILTER (
            WHERE (
                NEW.movement_type = 'funding'
                AND la.code = 'SYS_REWARD_FUNDING'
            ) OR (
                NEW.movement_type = 'grant'
                AND la.account_type = 'liability'
                AND la.owner_wallet_id IS NOT NULL
                AND la.bucket = 'earned'
            )
        ), 0)
      INTO posting_count, treasury_count, counter_count,
           treasury_delta, counter_delta
      FROM ledger_postings AS lp
      JOIN ledger_accounts AS la ON la.id = lp.account_id
     WHERE lp.transaction_id = NEW.ledger_transaction_id;

    IF posting_count <> 2 OR treasury_count <> 1 OR counter_count <> 1
       OR treasury_delta <> NEW.amount::numeric
       OR (
           (NEW.movement_type = 'funding' AND counter_delta <> NEW.amount::numeric)
           OR (NEW.movement_type = 'grant' AND counter_delta <> -NEW.amount::numeric)
       ) THEN
        RAISE EXCEPTION
            'reward movement % does not match its required two-account ledger transaction',
            NEW.id
            USING ERRCODE = '23514';
    END IF;

    RETURN NULL;
END;
$reward_movement$;

CREATE CONSTRAINT TRIGGER reward_movement_must_match_ledger
AFTER INSERT ON reward_mpt_allocation_movements
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW
EXECUTE FUNCTION reward_assert_movement_ledger();

-- The allocation counters must reconcile exactly to the immutable movement
-- history at commit: allocated = funding; consumed = grants; remaining = difference.
CREATE FUNCTION reward_assert_allocation_reconciled()
RETURNS trigger
LANGUAGE plpgsql
AS $$
DECLARE
    target_allocation_id UUID;
    expected_funding NUMERIC;
    expected_grants NUMERIC;
    stored_allocated BIGINT;
    stored_remaining BIGINT;
    stored_consumed BIGINT;
BEGIN
    IF TG_TABLE_NAME = 'reward_mpt_allocations' THEN
        target_allocation_id := NEW.id;
    ELSE
        target_allocation_id := NEW.allocation_id;
    END IF;

    SELECT allocated_amount, remaining_amount, consumed_amount
      INTO stored_allocated, stored_remaining, stored_consumed
      FROM reward_mpt_allocations
     WHERE id = target_allocation_id;

    IF NOT FOUND THEN
        RETURN NULL;
    END IF;

    SELECT
        COALESCE(sum(amount) FILTER (WHERE movement_type = 'funding'), 0),
        COALESCE(sum(amount) FILTER (WHERE movement_type = 'grant'), 0)
      INTO expected_funding, expected_grants
      FROM reward_mpt_allocation_movements
     WHERE allocation_id = target_allocation_id;

    IF expected_funding <> stored_allocated
       OR expected_grants <> stored_consumed
       OR stored_remaining <> stored_allocated - stored_consumed THEN
        RAISE EXCEPTION
            'reward allocation % does not reconcile with its movement history',
            target_allocation_id
            USING ERRCODE = '23514';
    END IF;

    RETURN NULL;
END;
$$;

CREATE CONSTRAINT TRIGGER reward_allocation_counters_reconcile
AFTER INSERT OR UPDATE ON reward_mpt_allocations
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW
EXECUTE FUNCTION reward_assert_allocation_reconciled();

CREATE CONSTRAINT TRIGGER reward_movement_counters_reconcile
AFTER INSERT ON reward_mpt_allocation_movements
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW
EXECUTE FUNCTION reward_assert_allocation_reconciled();

COMMIT;
