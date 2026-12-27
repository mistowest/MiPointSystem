-- Allow integrations to read only the orders they created on their bound platform.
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
            'orders:create',
            'orders:read'
        ]::text[]
    );

COMMIT;
