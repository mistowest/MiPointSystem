-- Integration identities and hashed, scoped bearer API keys.
BEGIN;

CREATE TABLE integration_clients (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name TEXT NOT NULL CHECK (length(btrim(name)) BETWEEN 1 AND 80),
    status TEXT NOT NULL DEFAULT 'active'
        CHECK (status IN ('active', 'suspended', 'revoked')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE integration_api_keys (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    integration_id UUID NOT NULL REFERENCES integration_clients(id),
    secret_hash BYTEA NOT NULL UNIQUE CHECK (octet_length(secret_hash) = 32),
    scopes TEXT[] NOT NULL
        CHECK (
            cardinality(scopes) > 0
            AND scopes <@ ARRAY[
                'identity:read',
                'identity:write',
                'wallet:read',
                'wallet:write',
                'rewards:fund',
                'rewards:grant',
                'payments:write'
            ]::text[]
        ),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ,
    revoked_at TIMESTAMPTZ,
    last_used_at TIMESTAMPTZ,
    CHECK (expires_at IS NULL OR expires_at > created_at)
);

CREATE INDEX idx_integration_api_keys_client
    ON integration_api_keys(integration_id, created_at DESC);

CREATE FUNCTION integration_api_key_protect_identity()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF NEW.id IS DISTINCT FROM OLD.id
       OR NEW.integration_id IS DISTINCT FROM OLD.integration_id
       OR NEW.secret_hash IS DISTINCT FROM OLD.secret_hash
       OR NEW.scopes IS DISTINCT FROM OLD.scopes
       OR NEW.created_at IS DISTINCT FROM OLD.created_at
       OR NEW.expires_at IS DISTINCT FROM OLD.expires_at THEN
        RAISE EXCEPTION 'integration API key identity, secret and scopes are immutable'
            USING ERRCODE = '55000';
    END IF;

    IF OLD.revoked_at IS NOT NULL AND NEW.revoked_at IS DISTINCT FROM OLD.revoked_at THEN
        RAISE EXCEPTION 'revoked integration API keys cannot be reactivated'
            USING ERRCODE = '55000';
    END IF;

    RETURN NEW;
END;
$$;

CREATE TRIGGER integration_api_keys_protect_identity
BEFORE UPDATE ON integration_api_keys
FOR EACH ROW
EXECUTE FUNCTION integration_api_key_protect_identity();

CREATE TRIGGER integration_api_keys_reject_delete
BEFORE DELETE OR TRUNCATE ON integration_api_keys
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

CREATE TRIGGER integration_clients_reject_delete
BEFORE DELETE OR TRUNCATE ON integration_clients
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

COMMIT;
