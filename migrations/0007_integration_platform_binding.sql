-- Bind integration credentials to one verified external identity platform.
BEGIN;

ALTER TABLE integration_clients
    ADD COLUMN platform TEXT;

ALTER TABLE integration_clients
    ADD CONSTRAINT integration_clients_platform_format
    CHECK (
        platform IS NULL
        OR (
            platform = lower(platform)
            AND platform ~ '^[a-z0-9_-]{2,32}$'
        )
    );

CREATE FUNCTION integration_client_platform_immutable()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF OLD.platform IS NOT NULL AND NEW.platform IS DISTINCT FROM OLD.platform THEN
        RAISE EXCEPTION 'integration platform cannot be changed after assignment'
            USING ERRCODE = '55000';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER integration_clients_protect_platform
BEFORE UPDATE ON integration_clients
FOR EACH ROW
EXECUTE FUNCTION integration_client_platform_immutable();

COMMIT;
