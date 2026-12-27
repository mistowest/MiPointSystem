-- Provider-neutral payment attempts and append-only verified event inbox.
BEGIN;

ALTER TABLE commerce_orders
    ADD CONSTRAINT commerce_orders_payment_snapshot_unique
    UNIQUE (id, currency, total_amount);

CREATE TABLE commerce_payment_attempts (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    order_id UUID NOT NULL,
    provider TEXT NOT NULL
        CHECK (provider ~ '^[a-z0-9_-]{2,32}
        CHECK (provider_reference IS NULL OR length(btrim(provider_reference)) BETWEEN 1 AND 200),
    currency TEXT NOT NULL CHECK (currency IN ('BRL', 'MPT')),
    amount BIGINT NOT NULL CHECK (amount > 0),
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN (
            'pending', 'processing', 'succeeded', 'failed',
            'cancelled', 'manual_review', 'refund_pending', 'refunded'
        )),
    idempotency_scope TEXT NOT NULL
        CHECK (length(btrim(idempotency_scope)) BETWEEN 1 AND 128),
    idempotency_key TEXT NOT NULL
        CHECK (length(btrim(idempotency_key)) BETWEEN 1 AND 128),
    request_hash BYTEA NOT NULL CHECK (octet_length(request_hash) = 32),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    succeeded_at TIMESTAMPTZ,
    CONSTRAINT commerce_payment_attempts_order_snapshot_fk
        FOREIGN KEY (order_id, currency, amount)
        REFERENCES commerce_orders(id, currency, total_amount),
    CONSTRAINT commerce_payment_attempts_idempotency_unique
        UNIQUE (idempotency_scope, idempotency_key),
    CONSTRAINT commerce_payment_attempts_provider_reference_unique
        UNIQUE (provider, provider_reference),
    CONSTRAINT commerce_payment_attempts_provider_idempotency_unique
        UNIQUE (provider, provider_idempotency_key),
    CONSTRAINT commerce_payment_attempts_id_provider_unique
        UNIQUE (id, provider)
);

CREATE INDEX idx_commerce_payment_attempts_order
    ON commerce_payment_attempts(order_id, created_at DESC, id DESC);
CREATE UNIQUE INDEX idx_commerce_payment_attempts_one_active_per_order
    ON commerce_payment_attempts(order_id)
    WHERE status IN ('pending', 'processing', 'manual_review');

CREATE TABLE commerce_payment_events (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    attempt_id UUID NOT NULL,
    provider TEXT NOT NULL CHECK (provider ~ '^[a-z0-9_-]{2,32}$'),
    provider_event_id TEXT NOT NULL
        CHECK (length(btrim(provider_event_id)) BETWEEN 1 AND 200),
    event_type TEXT NOT NULL
        CHECK (event_type IN ('payment.processing', 'payment.succeeded', 'payment.failed', 'payment.cancelled')),
    payload_hash BYTEA NOT NULL CHECK (octet_length(payload_hash) = 32),
    disposition TEXT NOT NULL
        CHECK (disposition IN ('applied', 'duplicate_state', 'manual_review')),
    received_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT commerce_payment_events_provider_event_unique
        UNIQUE (provider, provider_event_id),
    CONSTRAINT commerce_payment_events_attempt_provider_fk
        FOREIGN KEY (attempt_id, provider)
        REFERENCES commerce_payment_attempts(id, provider)
);

CREATE INDEX idx_commerce_payment_events_attempt
    ON commerce_payment_events(attempt_id, received_at, id);

CREATE FUNCTION commerce_payment_attempt_protect()
RETURNS trigger
LANGUAGE plpgsql
AS $commerce_payment_attempt$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'commerce payment attempts cannot be deleted'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.id IS DISTINCT FROM OLD.id
       OR NEW.order_id IS DISTINCT FROM OLD.order_id
       OR NEW.provider IS DISTINCT FROM OLD.provider
       OR NEW.currency IS DISTINCT FROM OLD.currency
       OR NEW.amount IS DISTINCT FROM OLD.amount
       OR NEW.idempotency_scope IS DISTINCT FROM OLD.idempotency_scope
       OR NEW.idempotency_key IS DISTINCT FROM OLD.idempotency_key
       OR NEW.request_hash IS DISTINCT FROM OLD.request_hash
       OR NEW.created_at IS DISTINCT FROM OLD.created_at THEN
        RAISE EXCEPTION 'commerce payment attempt identity is immutable'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.provider_reference IS DISTINCT FROM OLD.provider_reference
       AND (OLD.provider_reference IS NOT NULL OR NEW.provider_reference IS NULL) THEN
        RAISE EXCEPTION 'payment provider reference can only be assigned once'
            USING ERRCODE = '55000';
    END IF;

    IF OLD.succeeded_at IS NOT NULL
       AND NEW.succeeded_at IS DISTINCT FROM OLD.succeeded_at THEN
        RAISE EXCEPTION 'payment success timestamp is immutable'
            USING ERRCODE = '55000';
    END IF;

    IF OLD.succeeded_at IS NULL
       AND NEW.succeeded_at IS NOT NULL
       AND NEW.status <> 'succeeded' THEN
        RAISE EXCEPTION 'payment success timestamp requires succeeded status'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.status IS DISTINCT FROM OLD.status
       AND NOT (
           (OLD.status = 'pending' AND NEW.status IN ('processing', 'succeeded', 'failed', 'cancelled', 'manual_review'))
           OR (OLD.status = 'processing' AND NEW.status IN ('succeeded', 'failed', 'cancelled', 'manual_review'))
           OR (OLD.status IN ('failed', 'cancelled') AND NEW.status = 'manual_review')
           OR (OLD.status = 'manual_review' AND NEW.status IN ('succeeded', 'failed', 'cancelled'))
           OR (OLD.status = 'succeeded' AND NEW.status IN ('refund_pending', 'manual_review'))
           OR (OLD.status = 'refund_pending' AND NEW.status = 'refunded')
       ) THEN
        RAISE EXCEPTION 'invalid commerce payment attempt status transition'
            USING ERRCODE = '55000';
    END IF;

    RETURN NEW;
END;
$commerce_payment_attempt$;

CREATE TRIGGER commerce_payment_attempts_protect
BEFORE UPDATE OR DELETE ON commerce_payment_attempts
FOR EACH ROW
EXECUTE FUNCTION commerce_payment_attempt_protect();

CREATE TRIGGER commerce_payment_attempts_reject_truncate
BEFORE TRUNCATE ON commerce_payment_attempts
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

CREATE FUNCTION commerce_payment_event_reject_mutation()
RETURNS trigger
LANGUAGE plpgsql
AS $commerce_payment_event$
BEGIN
    RAISE EXCEPTION 'commerce payment events are append-only'
        USING ERRCODE = '55000';
END;
$commerce_payment_event$;

CREATE TRIGGER commerce_payment_events_reject_update_delete
BEFORE UPDATE OR DELETE ON commerce_payment_events
FOR EACH ROW
EXECUTE FUNCTION commerce_payment_event_reject_mutation();

CREATE TRIGGER commerce_payment_events_reject_truncate
BEFORE TRUNCATE ON commerce_payment_events
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

COMMIT;
),
    provider_idempotency_key TEXT NOT NULL
        CHECK (length(btrim(provider_idempotency_key)) BETWEEN 1 AND 128),
    provider_reference TEXT
        CHECK (provider_reference IS NULL OR length(btrim(provider_reference)) BETWEEN 1 AND 200),
    currency TEXT NOT NULL CHECK (currency IN ('BRL', 'MPT')),
    amount BIGINT NOT NULL CHECK (amount > 0),
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN (
            'pending', 'processing', 'succeeded', 'failed',
            'cancelled', 'manual_review', 'refund_pending', 'refunded'
        )),
    idempotency_scope TEXT NOT NULL
        CHECK (length(btrim(idempotency_scope)) BETWEEN 1 AND 128),
    idempotency_key TEXT NOT NULL
        CHECK (length(btrim(idempotency_key)) BETWEEN 1 AND 128),
    request_hash BYTEA NOT NULL CHECK (octet_length(request_hash) = 32),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    succeeded_at TIMESTAMPTZ,
    CONSTRAINT commerce_payment_attempts_order_snapshot_fk
        FOREIGN KEY (order_id, currency, amount)
        REFERENCES commerce_orders(id, currency, total_amount),
    CONSTRAINT commerce_payment_attempts_idempotency_unique
        UNIQUE (idempotency_scope, idempotency_key),
    CONSTRAINT commerce_payment_attempts_provider_reference_unique
        UNIQUE (provider, provider_reference),
    CONSTRAINT commerce_payment_attempts_id_provider_unique
        UNIQUE (id, provider)
);

CREATE INDEX idx_commerce_payment_attempts_order
    ON commerce_payment_attempts(order_id, created_at DESC, id DESC);
CREATE UNIQUE INDEX idx_commerce_payment_attempts_one_active_per_order
    ON commerce_payment_attempts(order_id)
    WHERE status IN ('pending', 'processing', 'manual_review');

CREATE TABLE commerce_payment_events (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    attempt_id UUID NOT NULL,
    provider TEXT NOT NULL CHECK (provider ~ '^[a-z0-9_-]{2,32}$'),
    provider_event_id TEXT NOT NULL
        CHECK (length(btrim(provider_event_id)) BETWEEN 1 AND 200),
    event_type TEXT NOT NULL
        CHECK (event_type IN ('payment.processing', 'payment.succeeded', 'payment.failed', 'payment.cancelled')),
    payload_hash BYTEA NOT NULL CHECK (octet_length(payload_hash) = 32),
    disposition TEXT NOT NULL
        CHECK (disposition IN ('applied', 'duplicate_state', 'manual_review')),
    received_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT commerce_payment_events_provider_event_unique
        UNIQUE (provider, provider_event_id),
    CONSTRAINT commerce_payment_events_attempt_provider_fk
        FOREIGN KEY (attempt_id, provider)
        REFERENCES commerce_payment_attempts(id, provider)
);

CREATE INDEX idx_commerce_payment_events_attempt
    ON commerce_payment_events(attempt_id, received_at, id);

CREATE FUNCTION commerce_payment_attempt_protect()
RETURNS trigger
LANGUAGE plpgsql
AS $commerce_payment_attempt$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'commerce payment attempts cannot be deleted'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.id IS DISTINCT FROM OLD.id
       OR NEW.order_id IS DISTINCT FROM OLD.order_id
       OR NEW.provider IS DISTINCT FROM OLD.provider
       OR NEW.currency IS DISTINCT FROM OLD.currency
       OR NEW.amount IS DISTINCT FROM OLD.amount
       OR NEW.idempotency_scope IS DISTINCT FROM OLD.idempotency_scope
       OR NEW.idempotency_key IS DISTINCT FROM OLD.idempotency_key
       OR NEW.request_hash IS DISTINCT FROM OLD.request_hash
       OR NEW.created_at IS DISTINCT FROM OLD.created_at THEN
        RAISE EXCEPTION 'commerce payment attempt identity is immutable'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.provider_reference IS DISTINCT FROM OLD.provider_reference
       AND (OLD.provider_reference IS NOT NULL OR NEW.provider_reference IS NULL) THEN
        RAISE EXCEPTION 'payment provider reference can only be assigned once'
            USING ERRCODE = '55000';
    END IF;

    IF OLD.succeeded_at IS NOT NULL
       AND NEW.succeeded_at IS DISTINCT FROM OLD.succeeded_at THEN
        RAISE EXCEPTION 'payment success timestamp is immutable'
            USING ERRCODE = '55000';
    END IF;

    IF OLD.succeeded_at IS NULL
       AND NEW.succeeded_at IS NOT NULL
       AND NEW.status <> 'succeeded' THEN
        RAISE EXCEPTION 'payment success timestamp requires succeeded status'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.status IS DISTINCT FROM OLD.status
       AND NOT (
           (OLD.status = 'pending' AND NEW.status IN ('processing', 'succeeded', 'failed', 'cancelled', 'manual_review'))
           OR (OLD.status = 'processing' AND NEW.status IN ('succeeded', 'failed', 'cancelled', 'manual_review'))
           OR (OLD.status IN ('failed', 'cancelled') AND NEW.status = 'manual_review')
           OR (OLD.status = 'manual_review' AND NEW.status IN ('succeeded', 'failed', 'cancelled'))
           OR (OLD.status = 'succeeded' AND NEW.status IN ('refund_pending', 'manual_review'))
           OR (OLD.status = 'refund_pending' AND NEW.status = 'refunded')
       ) THEN
        RAISE EXCEPTION 'invalid commerce payment attempt status transition'
            USING ERRCODE = '55000';
    END IF;

    RETURN NEW;
END;
$commerce_payment_attempt$;

CREATE TRIGGER commerce_payment_attempts_protect
BEFORE UPDATE OR DELETE ON commerce_payment_attempts
FOR EACH ROW
EXECUTE FUNCTION commerce_payment_attempt_protect();

CREATE TRIGGER commerce_payment_attempts_reject_truncate
BEFORE TRUNCATE ON commerce_payment_attempts
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

CREATE FUNCTION commerce_payment_event_reject_mutation()
RETURNS trigger
LANGUAGE plpgsql
AS $commerce_payment_event$
BEGIN
    RAISE EXCEPTION 'commerce payment events are append-only'
        USING ERRCODE = '55000';
END;
$commerce_payment_event$;

CREATE TRIGGER commerce_payment_events_reject_update_delete
BEFORE UPDATE OR DELETE ON commerce_payment_events
FOR EACH ROW
EXECUTE FUNCTION commerce_payment_event_reject_mutation();

CREATE TRIGGER commerce_payment_events_reject_truncate
BEFORE TRUNCATE ON commerce_payment_events
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

COMMIT;
