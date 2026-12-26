-- Preserve the exact post-movement allocation balance for stable idempotent receipts.
BEGIN;

ALTER TABLE reward_mpt_allocation_movements
    ADD COLUMN remaining_after BIGINT;

-- Reconstruct historical snapshots in immutable movement order.
ALTER TABLE reward_mpt_allocation_movements
    DISABLE TRIGGER reward_allocation_movements_immutable;

WITH movement_snapshots AS (
    SELECT
        id,
        sum(
            CASE
                WHEN movement_type = 'funding' THEN amount::numeric
                ELSE -amount::numeric
            END
        ) OVER (
            PARTITION BY allocation_id
            ORDER BY created_at, id
            ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW
        )::bigint AS remaining_after
    FROM reward_mpt_allocation_movements
)
UPDATE reward_mpt_allocation_movements AS movement
   SET remaining_after = snapshot.remaining_after
  FROM movement_snapshots AS snapshot
 WHERE movement.id = snapshot.id;

ALTER TABLE reward_mpt_allocation_movements
    ENABLE TRIGGER reward_allocation_movements_immutable;

ALTER TABLE reward_mpt_allocation_movements
    ALTER COLUMN remaining_after SET NOT NULL,
    ADD CONSTRAINT reward_mpt_movement_remaining_nonnegative
        CHECK (remaining_after >= 0);


-- Validate every immutable post-movement balance against the ordered movement history.
CREATE OR REPLACE FUNCTION reward_assert_allocation_reconciled()
RETURNS trigger
LANGUAGE plpgsql
AS $reward_snapshot$
DECLARE
    target_allocation_id UUID;
    expected_funding NUMERIC;
    expected_grants NUMERIC;
    stored_allocated BIGINT;
    stored_remaining BIGINT;
    stored_consumed BIGINT;
    invalid_snapshot_count BIGINT;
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

    SELECT count(*)
      INTO invalid_snapshot_count
      FROM (
          SELECT remaining_after,
                 sum(
                     CASE
                         WHEN movement_type = 'funding' THEN amount::numeric
                         ELSE -amount::numeric
                     END
                 ) OVER (
                     ORDER BY created_at, id
                     ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW
                 ) AS expected_remaining
            FROM reward_mpt_allocation_movements
           WHERE allocation_id = target_allocation_id
      ) AS ordered_movements
     WHERE remaining_after::numeric <> expected_remaining;

    IF invalid_snapshot_count <> 0 THEN
        RAISE EXCEPTION
            'reward allocation % has inconsistent movement balance snapshots',
            target_allocation_id
            USING ERRCODE = '23514';
    END IF;

    RETURN NULL;
END;
$reward_snapshot$;

COMMIT;
