-- Short-lived, fully funded wallet purchase holds.
BEGIN;

CREATE TABLE wallet_purchase_reservations (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    wallet_id UUID NOT NULL REFERENCES wallets(id),
    integration_id UUID NOT NULL REFERENCES integration_clients(id),
    idempotency_scope TEXT NOT NULL CHECK (length(btrim(idempotency_scope)) > 0),
    idempotency_key TEXT NOT NULL CHECK (length(btrim(idempotency_key)) > 0),
    request_hash BYTEA NOT NULL CHECK (octet_length(request_hash) = 32),
    amount BIGINT NOT NULL CHECK (amount > 0),
    description TEXT NOT NULL CHECK (length(btrim(description)) > 0),
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'committed', 'released', 'expired')),
    expires_at TIMESTAMPTZ NOT NULL,
    ledger_transaction_id UUID UNIQUE REFERENCES ledger_transactions(id),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    terminal_at TIMESTAMPTZ,
    CONSTRAINT wallet_purchase_reservations_idempotency_unique
        UNIQUE (idempotency_scope, idempotency_key),
    CONSTRAINT wallet_purchase_reservations_terminal_state
        CHECK (
            (status = 'pending' AND ledger_transaction_id IS NULL AND terminal_at IS NULL)
            OR (status = 'committed' AND ledger_transaction_id IS NOT NULL AND terminal_at IS NOT NULL)
            OR (status IN ('released', 'expired') AND ledger_transaction_id IS NULL AND terminal_at IS NOT NULL)
        )
);

CREATE INDEX idx_wallet_purchase_reservations_expiry
    ON wallet_purchase_reservations(expires_at, id)
    WHERE status = 'pending';

CREATE INDEX idx_wallet_purchase_reservations_wallet_pending
    ON wallet_purchase_reservations(wallet_id, expires_at)
    WHERE status = 'pending';

CREATE TABLE wallet_purchase_reservation_buckets (
    reservation_id UUID NOT NULL REFERENCES wallet_purchase_reservations(id),
    wallet_id UUID NOT NULL REFERENCES wallets(id),
    bucket TEXT NOT NULL CHECK (bucket IN ('promotional', 'earned', 'purchased')),
    account_id UUID NOT NULL,
    amount BIGINT NOT NULL CHECK (amount > 0),
    PRIMARY KEY (reservation_id, bucket),
    FOREIGN KEY (account_id, wallet_id, bucket)
        REFERENCES ledger_accounts(id, owner_wallet_id, bucket)
);

CREATE INDEX idx_wallet_purchase_reservation_buckets_account
    ON wallet_purchase_reservation_buckets(account_id);

CREATE FUNCTION wallet_purchase_reservation_assert_funded()
RETURNS trigger
LANGUAGE plpgsql
AS $reservation_funded$
DECLARE
    target_reservation_id UUID;
    expected_amount BIGINT;
    allocated_amount NUMERIC;
BEGIN
    IF TG_TABLE_NAME = 'wallet_purchase_reservations' THEN
        target_reservation_id := NEW.id;
    ELSE
        target_reservation_id := NEW.reservation_id;
    END IF;

    SELECT amount INTO expected_amount
      FROM wallet_purchase_reservations
     WHERE id = target_reservation_id;

    IF NOT FOUND THEN
        RETURN NULL;
    END IF;

    SELECT COALESCE(sum(amount::numeric), 0)
      INTO allocated_amount
      FROM wallet_purchase_reservation_buckets
     WHERE reservation_id = target_reservation_id;

    IF allocated_amount <> expected_amount::numeric THEN
        RAISE EXCEPTION
            'purchase reservation % allocations do not equal reserved amount',
            target_reservation_id
            USING ERRCODE = '23514';
    END IF;

    RETURN NULL;
END;
$reservation_funded$;

CREATE CONSTRAINT TRIGGER wallet_purchase_reservation_amount_funded
AFTER INSERT ON wallet_purchase_reservations
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW
EXECUTE FUNCTION wallet_purchase_reservation_assert_funded();

CREATE CONSTRAINT TRIGGER wallet_purchase_reservation_allocations_funded
AFTER INSERT ON wallet_purchase_reservation_buckets
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW
EXECUTE FUNCTION wallet_purchase_reservation_assert_funded();

CREATE FUNCTION wallet_purchase_reservation_protect()
RETURNS trigger
LANGUAGE plpgsql
AS $reservation$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'purchase reservations cannot be deleted'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.id IS DISTINCT FROM OLD.id
       OR NEW.wallet_id IS DISTINCT FROM OLD.wallet_id
       OR NEW.integration_id IS DISTINCT FROM OLD.integration_id
       OR NEW.idempotency_scope IS DISTINCT FROM OLD.idempotency_scope
       OR NEW.idempotency_key IS DISTINCT FROM OLD.idempotency_key
       OR NEW.request_hash IS DISTINCT FROM OLD.request_hash
       OR NEW.amount IS DISTINCT FROM OLD.amount
       OR NEW.description IS DISTINCT FROM OLD.description
       OR NEW.expires_at IS DISTINCT FROM OLD.expires_at
       OR NEW.created_at IS DISTINCT FROM OLD.created_at THEN
        RAISE EXCEPTION 'purchase reservation identity is immutable'
            USING ERRCODE = '55000';
    END IF;

    IF OLD.status <> 'pending'
       OR NEW.status NOT IN ('committed', 'released', 'expired')
       OR (NEW.status = 'committed' AND NEW.ledger_transaction_id IS NULL)
       OR (NEW.status <> 'committed' AND NEW.ledger_transaction_id IS NOT NULL)
       OR NEW.terminal_at IS NULL THEN
        RAISE EXCEPTION 'invalid purchase reservation state transition'
            USING ERRCODE = '55000';
    END IF;

    RETURN NEW;
END;
$reservation$;

CREATE TRIGGER wallet_purchase_reservations_protect
BEFORE UPDATE OR DELETE ON wallet_purchase_reservations
FOR EACH ROW
EXECUTE FUNCTION wallet_purchase_reservation_protect();

CREATE FUNCTION wallet_purchase_reservations_reject_truncate()
RETURNS trigger
LANGUAGE plpgsql
AS $reservation_truncate$
BEGIN
    RAISE EXCEPTION 'purchase reservations cannot be truncated'
        USING ERRCODE = '55000';
END;
$reservation_truncate$;

CREATE TRIGGER wallet_purchase_reservations_no_truncate
BEFORE TRUNCATE ON wallet_purchase_reservations
FOR EACH STATEMENT
EXECUTE FUNCTION wallet_purchase_reservations_reject_truncate();

CREATE FUNCTION wallet_purchase_reservation_buckets_immutable()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'purchase reservation allocations are immutable'
        USING ERRCODE = '55000';
END;
$$;

CREATE TRIGGER wallet_purchase_reservation_buckets_protect
BEFORE UPDATE OR DELETE OR TRUNCATE ON wallet_purchase_reservation_buckets
FOR EACH STATEMENT
EXECUTE FUNCTION wallet_purchase_reservation_buckets_immutable();

COMMIT;
