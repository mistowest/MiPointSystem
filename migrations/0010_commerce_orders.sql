-- Immutable order snapshots created from currently published catalog offers.
BEGIN;

ALTER TABLE integration_api_keys
    DROP CONSTRAINT integration_api_keys_scopes_check;

ALTER TABLE integration_api_keys
    ADD CONSTRAINT integration_api_keys_scopes_check
    CHECK (
        cardinality(scopes) > 0
        AND scopes <@ ARRAY[
            'identity:read',
            'identity:write',
            'wallet:read',
            'wallet:write',
            'rewards:fund',
            'rewards:grant',
            'payments:write',
            'catalog:read',
            'orders:create'
        ]::text[]
    );

CREATE TABLE commerce_orders (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    order_reference TEXT NOT NULL UNIQUE
        CHECK (order_reference ~ '^ORD-[A-F0-9]{32}' AND length(order_reference) = 36),
    integration_id UUID NOT NULL REFERENCES integration_clients(id),
    user_id UUID NOT NULL REFERENCES users(id),
    platform TEXT NOT NULL CHECK (platform ~ '^[a-z0-9_-]{2,32}$'),
    external_user_id TEXT NOT NULL
        CHECK (length(external_user_id) BETWEEN 1 AND 128
               AND external_user_id !~ '[[:space:]]'),
    currency TEXT NOT NULL CHECK (currency IN ('BRL', 'MPT')),
    total_amount BIGINT NOT NULL CHECK (total_amount > 0),
    status TEXT NOT NULL DEFAULT 'pending_payment'
        CHECK (status IN (
            'pending_payment', 'paid', 'fulfillment_pending',
            'fulfilled', 'cancelled', 'refund_pending', 'refunded'
        )),
    idempotency_scope TEXT NOT NULL CHECK (length(btrim(idempotency_scope)) BETWEEN 1 AND 128),
    idempotency_key TEXT NOT NULL CHECK (length(btrim(idempotency_key)) BETWEEN 1 AND 128),
    request_hash BYTEA NOT NULL CHECK (octet_length(request_hash) = 32),
    expires_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT commerce_orders_idempotency_unique
        UNIQUE (idempotency_scope, idempotency_key)
);

CREATE INDEX idx_commerce_orders_customer
    ON commerce_orders(user_id, created_at DESC, id DESC);
CREATE INDEX idx_commerce_orders_pending
    ON commerce_orders(created_at, id)
    WHERE status = 'pending_payment';

ALTER TABLE catalog_offers
    ADD CONSTRAINT catalog_offers_snapshot_reference_unique
    UNIQUE (id, product_id, version, currency, amount);

CREATE TABLE commerce_order_lines (
    order_id UUID NOT NULL REFERENCES commerce_orders(id),
    line_number SMALLINT NOT NULL CHECK (line_number > 0),
    product_id UUID NOT NULL REFERENCES catalog_products(id),
    offer_id UUID NOT NULL,
    sku_snapshot TEXT NOT NULL,
    product_name_snapshot TEXT NOT NULL,
    product_kind_snapshot TEXT NOT NULL
        CHECK (product_kind_snapshot IN ('digital', 'service')),
    offer_version_snapshot INTEGER NOT NULL CHECK (offer_version_snapshot > 0),
    currency TEXT NOT NULL CHECK (currency IN ('BRL', 'MPT')),
    quantity INTEGER NOT NULL CHECK (quantity BETWEEN 1 AND 100),
    unit_amount BIGINT NOT NULL CHECK (unit_amount > 0),
    line_total BIGINT NOT NULL CHECK (line_total > 0),
    PRIMARY KEY (order_id, line_number),
    FOREIGN KEY (offer_id, product_id, offer_version_snapshot, currency, unit_amount)
        REFERENCES catalog_offers(id, product_id, version, currency, amount),
    CHECK (line_total::numeric = unit_amount::numeric * quantity::numeric)
);

CREATE INDEX idx_commerce_order_lines_product
    ON commerce_order_lines(product_id, offer_id);

CREATE FUNCTION commerce_order_protect()
RETURNS trigger
LANGUAGE plpgsql
AS $commerce_order$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'commerce orders cannot be deleted'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.id IS DISTINCT FROM OLD.id
       OR NEW.order_reference IS DISTINCT FROM OLD.order_reference
       OR NEW.integration_id IS DISTINCT FROM OLD.integration_id
       OR NEW.user_id IS DISTINCT FROM OLD.user_id
       OR NEW.platform IS DISTINCT FROM OLD.platform
       OR NEW.external_user_id IS DISTINCT FROM OLD.external_user_id
       OR NEW.currency IS DISTINCT FROM OLD.currency
       OR NEW.total_amount IS DISTINCT FROM OLD.total_amount
       OR NEW.idempotency_scope IS DISTINCT FROM OLD.idempotency_scope
       OR NEW.idempotency_key IS DISTINCT FROM OLD.idempotency_key
       OR NEW.request_hash IS DISTINCT FROM OLD.request_hash
       OR NEW.expires_at IS DISTINCT FROM OLD.expires_at
       OR NEW.created_at IS DISTINCT FROM OLD.created_at THEN
        RAISE EXCEPTION 'commerce order snapshot is immutable'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.status IS DISTINCT FROM OLD.status
       AND NOT (
           (OLD.status = 'pending_payment' AND NEW.status IN ('paid', 'cancelled'))
           OR (OLD.status = 'paid' AND NEW.status IN ('fulfillment_pending', 'refund_pending'))
           OR (OLD.status = 'fulfillment_pending' AND NEW.status IN ('fulfilled', 'refund_pending'))
           OR (OLD.status = 'fulfilled' AND NEW.status = 'refund_pending')
           OR (OLD.status = 'refund_pending' AND NEW.status = 'refunded')
       ) THEN
        RAISE EXCEPTION 'invalid commerce order status transition'
            USING ERRCODE = '55000';
    END IF;

    RETURN NEW;
END;
$commerce_order$;

CREATE TRIGGER commerce_orders_protect
BEFORE UPDATE OR DELETE ON commerce_orders
FOR EACH ROW
EXECUTE FUNCTION commerce_order_protect();

CREATE TRIGGER commerce_orders_reject_truncate
BEFORE TRUNCATE ON commerce_orders
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

CREATE FUNCTION commerce_order_line_protect()
RETURNS trigger
LANGUAGE plpgsql
AS $commerce_order_line$
BEGIN
    RAISE EXCEPTION 'commerce order line snapshots are immutable'
        USING ERRCODE = '55000';
END;
$commerce_order_line$;

CREATE TRIGGER commerce_order_lines_protect
BEFORE UPDATE OR DELETE ON commerce_order_lines
FOR EACH ROW
EXECUTE FUNCTION commerce_order_line_protect();

CREATE TRIGGER commerce_order_lines_reject_truncate
BEFORE TRUNCATE ON commerce_order_lines
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

COMMIT;
),
    integration_id UUID NOT NULL REFERENCES integration_clients(id),
    user_id UUID NOT NULL REFERENCES users(id),
    platform TEXT NOT NULL CHECK (platform ~ '^[a-z0-9_-]{2,32}$'),
    external_user_id TEXT NOT NULL
        CHECK (length(external_user_id) BETWEEN 1 AND 128
               AND external_user_id !~ '[[:space:]]'),
    currency TEXT NOT NULL CHECK (currency IN ('BRL', 'MPT')),
    total_amount BIGINT NOT NULL CHECK (total_amount > 0),
    status TEXT NOT NULL DEFAULT 'pending_payment'
        CHECK (status IN (
            'pending_payment', 'paid', 'fulfillment_pending',
            'fulfilled', 'cancelled', 'refund_pending', 'refunded'
        )),
    idempotency_scope TEXT NOT NULL CHECK (length(btrim(idempotency_scope)) BETWEEN 1 AND 128),
    idempotency_key TEXT NOT NULL CHECK (length(btrim(idempotency_key)) BETWEEN 1 AND 128),
    request_hash BYTEA NOT NULL CHECK (octet_length(request_hash) = 32),
    expires_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT commerce_orders_idempotency_unique
        UNIQUE (idempotency_scope, idempotency_key)
);

CREATE INDEX idx_commerce_orders_customer
    ON commerce_orders(user_id, created_at DESC, id DESC);
CREATE INDEX idx_commerce_orders_pending
    ON commerce_orders(created_at, id)
    WHERE status = 'pending_payment';

ALTER TABLE catalog_offers
    ADD CONSTRAINT catalog_offers_snapshot_reference_unique
    UNIQUE (id, product_id, version, currency, amount);

CREATE TABLE commerce_order_lines (
    order_id UUID NOT NULL REFERENCES commerce_orders(id),
    line_number SMALLINT NOT NULL CHECK (line_number > 0),
    product_id UUID NOT NULL REFERENCES catalog_products(id),
    offer_id UUID NOT NULL,
    sku_snapshot TEXT NOT NULL,
    product_name_snapshot TEXT NOT NULL,
    product_kind_snapshot TEXT NOT NULL
        CHECK (product_kind_snapshot IN ('digital', 'service')),
    offer_version_snapshot INTEGER NOT NULL CHECK (offer_version_snapshot > 0),
    currency TEXT NOT NULL CHECK (currency IN ('BRL', 'MPT')),
    quantity INTEGER NOT NULL CHECK (quantity BETWEEN 1 AND 100),
    unit_amount BIGINT NOT NULL CHECK (unit_amount > 0),
    line_total BIGINT NOT NULL CHECK (line_total > 0),
    PRIMARY KEY (order_id, line_number),
    FOREIGN KEY (offer_id, product_id, offer_version_snapshot, currency, unit_amount)
        REFERENCES catalog_offers(id, product_id, version, currency, amount),
    CHECK (line_total::numeric = unit_amount::numeric * quantity::numeric)
);

CREATE INDEX idx_commerce_order_lines_product
    ON commerce_order_lines(product_id, offer_id);

CREATE FUNCTION commerce_order_protect()
RETURNS trigger
LANGUAGE plpgsql
AS $commerce_order$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'commerce orders cannot be deleted'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.id IS DISTINCT FROM OLD.id
       OR NEW.order_reference IS DISTINCT FROM OLD.order_reference
       OR NEW.integration_id IS DISTINCT FROM OLD.integration_id
       OR NEW.user_id IS DISTINCT FROM OLD.user_id
       OR NEW.platform IS DISTINCT FROM OLD.platform
       OR NEW.external_user_id IS DISTINCT FROM OLD.external_user_id
       OR NEW.currency IS DISTINCT FROM OLD.currency
       OR NEW.total_amount IS DISTINCT FROM OLD.total_amount
       OR NEW.idempotency_scope IS DISTINCT FROM OLD.idempotency_scope
       OR NEW.idempotency_key IS DISTINCT FROM OLD.idempotency_key
       OR NEW.request_hash IS DISTINCT FROM OLD.request_hash
       OR NEW.expires_at IS DISTINCT FROM OLD.expires_at
       OR NEW.created_at IS DISTINCT FROM OLD.created_at THEN
        RAISE EXCEPTION 'commerce order snapshot is immutable'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.status IS DISTINCT FROM OLD.status
       AND NOT (
           (OLD.status = 'pending_payment' AND NEW.status IN ('paid', 'cancelled'))
           OR (OLD.status = 'paid' AND NEW.status IN ('fulfillment_pending', 'refund_pending'))
           OR (OLD.status = 'fulfillment_pending' AND NEW.status IN ('fulfilled', 'refund_pending'))
           OR (OLD.status = 'fulfilled' AND NEW.status = 'refund_pending')
           OR (OLD.status = 'refund_pending' AND NEW.status = 'refunded')
       ) THEN
        RAISE EXCEPTION 'invalid commerce order status transition'
            USING ERRCODE = '55000';
    END IF;

    RETURN NEW;
END;
$commerce_order$;

CREATE TRIGGER commerce_orders_protect
BEFORE UPDATE OR DELETE ON commerce_orders
FOR EACH ROW
EXECUTE FUNCTION commerce_order_protect();

CREATE TRIGGER commerce_orders_reject_truncate
BEFORE TRUNCATE ON commerce_orders
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

CREATE FUNCTION commerce_order_line_protect()
RETURNS trigger
LANGUAGE plpgsql
AS $commerce_order_line$
BEGIN
    RAISE EXCEPTION 'commerce order line snapshots are immutable'
        USING ERRCODE = '55000';
END;
$commerce_order_line$;

CREATE TRIGGER commerce_order_lines_protect
BEFORE UPDATE OR DELETE ON commerce_order_lines
FOR EACH ROW
EXECUTE FUNCTION commerce_order_line_protect();

CREATE TRIGGER commerce_order_lines_reject_truncate
BEFORE TRUNCATE ON commerce_order_lines
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();


CREATE FUNCTION commerce_order_assert_total()
RETURNS trigger
LANGUAGE plpgsql
AS $commerce_order_total$
DECLARE
    target_order_id UUID;
    expected_total BIGINT;
    expected_currency TEXT;
    line_count BIGINT;
    actual_total NUMERIC;
    currency_count BIGINT;
    actual_currency TEXT;
BEGIN
    IF TG_TABLE_NAME = 'commerce_orders' THEN
        target_order_id := NEW.id;
    ELSE
        target_order_id := NEW.order_id;
    END IF;

    SELECT total_amount, currency
      INTO expected_total, expected_currency
      FROM commerce_orders
     WHERE id = target_order_id;

    IF NOT FOUND THEN
        RETURN NULL;
    END IF;

    SELECT count(*), COALESCE(sum(line_total::numeric), 0),
           count(DISTINCT currency), min(currency)
      INTO line_count, actual_total, currency_count, actual_currency
      FROM commerce_order_lines
     WHERE order_id = target_order_id;

    IF line_count = 0
       OR actual_total <> expected_total::numeric
       OR currency_count <> 1
       OR actual_currency <> expected_currency THEN
        RAISE EXCEPTION 'commerce order lines do not match order total and currency'
            USING ERRCODE = '23514';
    END IF;

    RETURN NULL;
END;
$commerce_order_total$;

CREATE CONSTRAINT TRIGGER commerce_orders_total_check
AFTER INSERT ON commerce_orders
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW
EXECUTE FUNCTION commerce_order_assert_total();

CREATE CONSTRAINT TRIGGER commerce_order_lines_total_check
AFTER INSERT ON commerce_order_lines
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW
EXECUTE FUNCTION commerce_order_assert_total();

COMMIT;
