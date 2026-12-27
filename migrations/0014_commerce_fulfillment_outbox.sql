-- Durable, idempotent handoff from confirmed payment to fulfillment workers.
BEGIN;

CREATE TABLE commerce_fulfillment_tasks (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    order_id UUID NOT NULL UNIQUE REFERENCES commerce_orders(id),
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'processing', 'completed', 'manual_review')),
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    available_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    locked_by TEXT,
    locked_until TIMESTAMPTZ,
    delivery_reference TEXT,
    completed_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (
        (status = 'processing' AND locked_by IS NOT NULL AND locked_until IS NOT NULL)
        OR (status <> 'processing' AND locked_by IS NULL AND locked_until IS NULL)
    ),
    CHECK (
        (status = 'completed' AND delivery_reference IS NOT NULL AND completed_at IS NOT NULL)
        OR (status <> 'completed' AND delivery_reference IS NULL AND completed_at IS NULL)
    )
);

-- Backfill orders that were already paid before the outbox was introduced.
INSERT INTO commerce_fulfillment_tasks (order_id)
SELECT id
  FROM commerce_orders
 WHERE status IN ('paid', 'fulfillment_pending')
ON CONFLICT (order_id) DO NOTHING;

CREATE INDEX idx_commerce_fulfillment_tasks_pending
    ON commerce_fulfillment_tasks(available_at, created_at, id)
    WHERE status = 'pending';

CREATE INDEX idx_commerce_fulfillment_tasks_expired_leases
    ON commerce_fulfillment_tasks(locked_until, created_at, id)
    WHERE status = 'processing';

CREATE FUNCTION commerce_fulfillment_task_protect()
RETURNS trigger
LANGUAGE plpgsql
AS $commerce_fulfillment_task$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'commerce fulfillment tasks cannot be deleted'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.id IS DISTINCT FROM OLD.id
       OR NEW.order_id IS DISTINCT FROM OLD.order_id
       OR NEW.created_at IS DISTINCT FROM OLD.created_at THEN
        RAISE EXCEPTION 'commerce fulfillment task identity is immutable'
            USING ERRCODE = '55000';
    END IF;

    IF NEW.status IS DISTINCT FROM OLD.status
       AND NOT (
           (OLD.status = 'pending' AND NEW.status IN ('processing', 'manual_review'))
           OR (OLD.status = 'processing' AND NEW.status IN ('pending', 'completed', 'manual_review'))
           OR (OLD.status = 'manual_review' AND NEW.status = 'pending')
       ) THEN
        RAISE EXCEPTION 'invalid commerce fulfillment task status transition'
            USING ERRCODE = '55000';
    END IF;

    IF OLD.completed_at IS NOT NULL
       AND (NEW.completed_at IS DISTINCT FROM OLD.completed_at
            OR NEW.delivery_reference IS DISTINCT FROM OLD.delivery_reference
            OR NEW.status <> 'completed') THEN
        RAISE EXCEPTION 'completed fulfillment records are immutable'
            USING ERRCODE = '55000';
    END IF;

    RETURN NEW;
END;
$commerce_fulfillment_task$;

CREATE TRIGGER commerce_fulfillment_tasks_protect
BEFORE UPDATE OR DELETE ON commerce_fulfillment_tasks
FOR EACH ROW
EXECUTE FUNCTION commerce_fulfillment_task_protect();

CREATE TRIGGER commerce_fulfillment_tasks_reject_truncate
BEFORE TRUNCATE ON commerce_fulfillment_tasks
FOR EACH STATEMENT
EXECUTE FUNCTION ledger_reject_mutation();

COMMIT;
