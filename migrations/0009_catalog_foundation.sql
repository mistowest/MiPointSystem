-- Initial catalog definitions and versioned, single-currency offers.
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
            'catalog:read'
        ]::text[]
    );

CREATE TABLE catalog_products (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    sku TEXT NOT NULL UNIQUE
        CHECK (sku = upper(sku) AND sku ~ '^[A-Z0-9][A-Z0-9._-]{1,63}$'),
    name TEXT NOT NULL CHECK (length(btrim(name)) BETWEEN 1 AND 120),
    description TEXT NOT NULL DEFAULT ''
        CHECK (length(description) <= 4000),
    product_kind TEXT NOT NULL CHECK (product_kind IN ('digital', 'service')),
    status TEXT NOT NULL DEFAULT 'draft'
        CHECK (status IN ('draft', 'active', 'archived')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_catalog_products_active
    ON catalog_products(product_kind, sku)
    WHERE status = 'active';

CREATE TABLE catalog_offers (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    product_id UUID NOT NULL REFERENCES catalog_products(id),
    version INTEGER NOT NULL CHECK (version > 0),
    currency TEXT NOT NULL CHECK (currency IN ('BRL', 'MPT')),
    amount BIGINT NOT NULL CHECK (amount > 0),
    status TEXT NOT NULL DEFAULT 'draft'
        CHECK (status IN ('draft', 'published', 'retired')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (product_id, version),
    UNIQUE (id, product_id)
);

CREATE UNIQUE INDEX idx_catalog_offers_one_published_per_currency
    ON catalog_offers(product_id, currency)
    WHERE status = 'published';

CREATE FUNCTION catalog_product_protect()
RETURNS trigger
LANGUAGE plpgsql
AS $catalog_product$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'catalog products cannot be deleted'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.id IS DISTINCT FROM OLD.id
       OR NEW.sku IS DISTINCT FROM OLD.sku
       OR NEW.created_at IS DISTINCT FROM OLD.created_at THEN
        RAISE EXCEPTION 'catalog product identity is immutable'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.status IS DISTINCT FROM OLD.status
       AND NOT (
           (OLD.status = 'draft' AND NEW.status IN ('active', 'archived'))
           OR (OLD.status = 'active' AND NEW.status = 'archived')
       ) THEN
        RAISE EXCEPTION 'invalid catalog product status transition'
            USING ERRCODE = '55000';
    END IF;

    RETURN NEW;
END;
$catalog_product$;

CREATE TRIGGER catalog_products_protect
BEFORE UPDATE OR DELETE ON catalog_products
FOR EACH ROW
EXECUTE FUNCTION catalog_product_protect();

CREATE TRIGGER catalog_products_reject_truncate
BEFORE TRUNCATE ON catalog_products
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

CREATE FUNCTION catalog_offer_protect()
RETURNS trigger
LANGUAGE plpgsql
AS $catalog_offer$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'catalog offers cannot be deleted'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.id IS DISTINCT FROM OLD.id
       OR NEW.product_id IS DISTINCT FROM OLD.product_id
       OR NEW.version IS DISTINCT FROM OLD.version
       OR NEW.currency IS DISTINCT FROM OLD.currency
       OR NEW.amount IS DISTINCT FROM OLD.amount
       OR NEW.created_at IS DISTINCT FROM OLD.created_at THEN
        RAISE EXCEPTION 'catalog offer price and identity are immutable'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.status IS DISTINCT FROM OLD.status
       AND NOT (
           (OLD.status = 'draft' AND NEW.status IN ('published', 'retired'))
           OR (OLD.status = 'published' AND NEW.status = 'retired')
       ) THEN
        RAISE EXCEPTION 'invalid catalog offer status transition'
            USING ERRCODE = '55000';
    END IF;

    RETURN NEW;
END;
$catalog_offer$;

CREATE TRIGGER catalog_offers_protect
BEFORE UPDATE OR DELETE ON catalog_offers
FOR EACH ROW
EXECUTE FUNCTION catalog_offer_protect();

CREATE TRIGGER catalog_offers_reject_truncate
BEFORE TRUNCATE ON catalog_offers
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

COMMIT;
