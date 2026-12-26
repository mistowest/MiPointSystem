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

COMMIT;
