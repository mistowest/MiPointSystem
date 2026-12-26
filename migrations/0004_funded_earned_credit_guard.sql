-- Prevent earned wallet credits from bypassing funded reward allocations.
-- Every new earned liability must be backed by both treasury capacity and an
-- immutable grant movement linked to the same ledger transaction.
BEGIN;

CREATE FUNCTION reward_require_funded_earned_credit()
RETURNS trigger
LANGUAGE plpgsql
AS $reward_credit$
DECLARE
    target_transaction_id UUID;
    posting_count BIGINT;
    earned_credit_count BIGINT;
    treasury_count BIGINT;
    earned_credit_total NUMERIC;
    treasury_debit_total NUMERIC;
    allocation_movement_count BIGINT;
    grant_movement_count BIGINT;
    grant_movement_total NUMERIC;
BEGIN
    target_transaction_id := NEW.transaction_id;

    SELECT
        count(*),
        count(*) FILTER (
            WHERE la.account_type = 'liability'
              AND la.owner_wallet_id IS NOT NULL
              AND la.bucket = 'earned'
              AND lp.amount < 0
        ),
        count(*) FILTER (WHERE la.code = 'SYS_REWARD_TREASURY'),
        COALESCE(sum(-lp.amount::numeric) FILTER (
            WHERE la.account_type = 'liability'
              AND la.owner_wallet_id IS NOT NULL
              AND la.bucket = 'earned'
              AND lp.amount < 0
        ), 0),
        COALESCE(sum(lp.amount::numeric) FILTER (
            WHERE la.code = 'SYS_REWARD_TREASURY'
        ), 0)
      INTO posting_count, earned_credit_count, treasury_count,
           earned_credit_total, treasury_debit_total
      FROM ledger_postings AS lp
      JOIN ledger_accounts AS la ON la.id = lp.account_id
     WHERE lp.transaction_id = target_transaction_id;

    IF earned_credit_count = 0 THEN
        RETURN NULL;
    END IF;

    SELECT
        count(*),
        count(*) FILTER (WHERE movement_type = 'grant'),
        COALESCE(sum(amount) FILTER (WHERE movement_type = 'grant'), 0)
      INTO allocation_movement_count, grant_movement_count, grant_movement_total
      FROM reward_mpt_allocation_movements
     WHERE ledger_transaction_id = target_transaction_id;

    IF posting_count <> 2
       OR earned_credit_count <> 1
       OR treasury_count <> 1
       OR earned_credit_total <= 0
       OR treasury_debit_total <> earned_credit_total
       OR allocation_movement_count <> 1
       OR grant_movement_count <> 1
       OR grant_movement_total <> earned_credit_total THEN
        RAISE EXCEPTION
            'earned wallet credits must consume a funded reward allocation'
            USING ERRCODE = '23514';
    END IF;

    RETURN NULL;
END;
$reward_credit$;

CREATE CONSTRAINT TRIGGER earned_credit_requires_funded_treasury
AFTER INSERT ON ledger_postings
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW
EXECUTE FUNCTION reward_require_funded_earned_credit();

COMMIT;
