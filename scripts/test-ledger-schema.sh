#!/usr/bin/env bash
set -Eeuo pipefail

: "${TEST_DATABASE_URL:?TEST_DATABASE_URL must point to an empty PostgreSQL database}"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
psql_cmd=(psql "$TEST_DATABASE_URL" -X -v ON_ERROR_STOP=1)

"${psql_cmd[@]}" -f "$root/migrations/0001_initial_schema.sql"
"${psql_cmd[@]}" -f "$root/migrations/0002_ledger_invariants.sql"
"${psql_cmd[@]}" -f "$root/migrations/0003_reward_mpt_allocations.sql"
"${psql_cmd[@]}" -f "$root/migrations/0004_funded_earned_credit_guard.sql"
"${psql_cmd[@]}" -f "$root/migrations/0005_mpt_reconciliation.sql"
"${psql_cmd[@]}" -f "$root/migrations/0006_integration_authentication.sql"
"${psql_cmd[@]}" -f "$root/migrations/0007_integration_platform_binding.sql"
"${psql_cmd[@]}" -f "$root/migrations/0008_wallet_purchase_reservations.sql"
"${psql_cmd[@]}" -f "$root/migrations/0009_catalog_foundation.sql"
"${psql_cmd[@]}" -f "$root/migrations/0010_commerce_orders.sql"
"${psql_cmd[@]}" -f "$root/migrations/0011_commerce_payments.sql"
"${psql_cmd[@]}" -f "$root/migrations/0012_order_read_scope.sql"
"${psql_cmd[@]}" -f "$root/migrations/0013_zpay_reconciliation_tracking.sql"
"${psql_cmd[@]}" -f "$root/migrations/0014_commerce_fulfillment_outbox.sql"
"${psql_cmd[@]}" -f "$root/migrations/0015_fulfillment_integration_scopes.sql"

user_id="00000000-0000-4000-8000-000000000001"
wallet_id="00000000-0000-4000-8000-000000000002"
account_id="00000000-0000-4000-8000-000000000003"
valid_tx="00000000-0000-4000-8000-000000000010"
unbalanced_tx="00000000-0000-4000-8000-000000000011"
empty_tx="00000000-0000-4000-8000-000000000012"
reward_funding_tx="00000000-0000-4000-8000-000000000020"
reward_grant_tx="00000000-0000-4000-8000-000000000021"
invalid_reward_grant_tx="00000000-0000-4000-8000-000000000022"
unfunded_earned_tx="00000000-0000-4000-8000-000000000023"
untracked_treasury_grant_tx="00000000-0000-4000-8000-000000000024"
reward_allocation_id="00000000-0000-4000-8000-000000000030"
earned_account_id="00000000-0000-4000-8000-000000000031"
promotional_account_id="00000000-0000-4000-8000-000000000032"
integration_client_id="00000000-0000-4000-8000-000000000040"
integration_key_id="00000000-0000-4000-8000-000000000041"
reservation_id="00000000-0000-4000-8000-000000000050"
catalog_product_id="00000000-0000-4000-8000-000000000060"
catalog_offer_id="00000000-0000-4000-8000-000000000061"
commerce_order_id="00000000-0000-4000-8000-000000000070"
payment_attempt_id="00000000-0000-4000-8000-000000000080"
payment_event_id="00000000-0000-4000-8000-000000000081"
fulfillment_task_id="00000000-0000-4000-8000-000000000090"

"${psql_cmd[@]}" <<SQL
INSERT INTO users (id) VALUES ('$user_id');
INSERT INTO wallets (id, user_id) VALUES ('$wallet_id', '$user_id');
INSERT INTO integration_clients (id, name, platform)
VALUES ('$integration_client_id', 'Schema test integration', 'schema-test');
INSERT INTO integration_api_keys (id, integration_id, secret_hash, scopes)
VALUES (
    '$integration_key_id',
    '$integration_client_id',
    digest(convert_to('schema-test-token', 'UTF8'), 'sha256'),
    ARRAY['identity:read', 'orders:read', 'fulfillment:read', 'fulfillment:write']::text[]
);
INSERT INTO ledger_accounts (id, code, name, account_type, owner_wallet_id, bucket)
VALUES
    ('$account_id', 'TEST_WALLET_PURCHASED', 'Test purchased wallet liability',
     'liability', '$wallet_id', 'purchased'),
    ('$earned_account_id', 'TEST_WALLET_EARNED', 'Test earned wallet liability',
     'liability', '$wallet_id', 'earned'),
    ('$promotional_account_id', 'TEST_WALLET_PROMOTIONAL', 'Test promotional wallet liability',
     'liability', '$wallet_id', 'promotional');

BEGIN;

INSERT INTO ledger_transactions
    (id, idempotency_scope, idempotency_key, request_hash, transaction_type, description)
VALUES
    ('$valid_tx', 'integration:test', 'valid-transaction',
     decode(repeat('ab', 32), 'hex'), 'test', 'Balanced test transaction');
INSERT INTO ledger_postings (transaction_id, account_id, amount)
VALUES
    ('$valid_tx', (SELECT id FROM ledger_accounts WHERE code = 'SYS_MPT_ISSUANCE'), 100),
    ('$valid_tx', '$account_id', -100);
INSERT INTO wallet_balances (wallet_id, bucket, account_id, balance)
VALUES
    ('$wallet_id', 'purchased', '$account_id', 100),
    ('$wallet_id', 'earned', '$earned_account_id', 0),
    ('$wallet_id', 'promotional', '$promotional_account_id', 0);
INSERT INTO wallet_purchase_reservations
    (id, wallet_id, integration_id, idempotency_scope, idempotency_key,
     request_hash, amount, description, expires_at)
VALUES
    ('$reservation_id', '$wallet_id', '$integration_client_id',
     'integration:schema-test', 'reservation-schema-test',
     digest(convert_to('reservation-schema-test', 'UTF8'), 'sha256'),
     5, 'Schema test purchase reservation', now() + interval '2 minutes');
INSERT INTO wallet_purchase_reservation_buckets
    (reservation_id, wallet_id, bucket, account_id, amount)
VALUES ('$reservation_id', '$wallet_id', 'purchased', '$account_id', 5);
INSERT INTO catalog_products
    (id, sku, name, description, product_kind, status)
VALUES
    ('$catalog_product_id', 'SCHEMA-CATALOG-01', 'Schema catalog item',
     'Catalog schema fixture', 'digital', 'active');
INSERT INTO catalog_offers
    (id, product_id, version, currency, amount, status)
VALUES
    ('$catalog_offer_id', '$catalog_product_id', 1, 'BRL', 1290, 'published');
INSERT INTO commerce_orders
    (id, order_reference, integration_id, user_id, platform, external_user_id,
     currency, total_amount, idempotency_scope, idempotency_key, request_hash)
VALUES
    ('$commerce_order_id', 'ORD-00000000000040008000000000000070',
     '$integration_client_id', '$user_id', 'schema-test', 'schema-user-01',
     'BRL', 2580, 'integration:schema-test', 'order-schema-test',
     digest(convert_to('order-schema-test', 'UTF8'), 'sha256'));
INSERT INTO commerce_order_lines
    (order_id, line_number, product_id, offer_id, sku_snapshot,
     product_name_snapshot, product_kind_snapshot, offer_version_snapshot,
     currency, quantity, unit_amount, line_total)
VALUES
    ('$commerce_order_id', 1, '$catalog_product_id', '$catalog_offer_id',
     'SCHEMA-CATALOG-01', 'Schema catalog item', 'digital', 1,
     'BRL', 2, 1290, 2580);
INSERT INTO commerce_payment_attempts
    (id, order_id, provider, provider_idempotency_key, currency, amount,
     idempotency_scope, idempotency_key, request_hash)
VALUES
    ('$payment_attempt_id', '$commerce_order_id', 'schema-test',
     'mpt-00000000000040008000000000000080', 'BRL', 2580,
     'order:$commerce_order_id', 'payment-schema-test',
     digest(convert_to('payment-schema-test', 'UTF8'), 'sha256'));
INSERT INTO commerce_payment_events
    (id, attempt_id, provider, provider_event_id, event_type, payload_hash, disposition)
VALUES
    ('$payment_event_id', '$payment_attempt_id', 'schema-test', 'event-schema-01',
     'payment.processing', digest(convert_to('event-schema-01', 'UTF8'), 'sha256'), 'applied');
UPDATE commerce_payment_attempts SET status = 'processing'
WHERE id = '$payment_attempt_id';
UPDATE commerce_payment_attempts
   SET provider_reference = 'schema-provider-payment-01'
 WHERE id = '$payment_attempt_id';
UPDATE commerce_orders SET status = 'paid' WHERE id = '$commerce_order_id';
INSERT INTO commerce_fulfillment_tasks (id, order_id)
VALUES ('$fulfillment_task_id', '$commerce_order_id');
COMMIT;

-- Fund a 100 MPT allocation and consume 40 MPT through a reward grant.
BEGIN;
INSERT INTO ledger_transactions
    (id, idempotency_scope, idempotency_key, request_hash, transaction_type, description)
VALUES
    ('$reward_funding_tx', 'integration:rewards', 'reward-funding',
     decode(repeat('21', 32), 'hex'), 'reward_funding', 'Fund reward treasury');
INSERT INTO ledger_postings (transaction_id, account_id, amount)
VALUES
    ('$reward_funding_tx', (SELECT id FROM ledger_accounts WHERE code = 'SYS_REWARD_FUNDING'), 100),
    ('$reward_funding_tx', (SELECT id FROM ledger_accounts WHERE code = 'SYS_REWARD_TREASURY'), -100);
INSERT INTO reward_mpt_allocations
    (id, source_type, source_reference, allocated_amount, remaining_amount,
     consumed_amount, idempotency_scope, idempotency_key)
VALUES
    ('$reward_allocation_id', 'sales_share', 'sale:test-100',
     100, 100, 0, 'integration:rewards', 'allocation:test-100');
INSERT INTO reward_mpt_allocation_movements
    (allocation_id, ledger_transaction_id, movement_type, amount)
VALUES
    ('$reward_allocation_id', '$reward_funding_tx', 'funding', 100);
COMMIT;

BEGIN;
INSERT INTO ledger_transactions
    (id, idempotency_scope, idempotency_key, request_hash, transaction_type, description)
VALUES
    ('$reward_grant_tx', 'integration:rewards', 'reward-grant',
     decode(repeat('22', 32), 'hex'), 'reward_grant', 'Consume reward allocation');
INSERT INTO ledger_postings (transaction_id, account_id, amount)
VALUES
    ('$reward_grant_tx', (SELECT id FROM ledger_accounts WHERE code = 'SYS_REWARD_TREASURY'), 40),
    ('$reward_grant_tx', '$earned_account_id', -40);
UPDATE reward_mpt_allocations
   SET remaining_amount = 60, consumed_amount = 40
 WHERE id = '$reward_allocation_id';
UPDATE wallet_balances
   SET balance = 40
 WHERE wallet_id = '$wallet_id' AND bucket = 'earned';
INSERT INTO reward_mpt_allocation_movements
    (allocation_id, ledger_transaction_id, movement_type, amount)
VALUES
    ('$reward_allocation_id', '$reward_grant_tx', 'grant', 40);
COMMIT;

DO \$\$
BEGIN
    IF (SELECT remaining_amount FROM reward_mpt_allocations
         WHERE id = '$reward_allocation_id') <> 60 THEN
        RAISE EXCEPTION 'reward allocation remaining amount did not reconcile';
    END IF;
    IF (SELECT consumed_amount FROM reward_mpt_allocations
         WHERE id = '$reward_allocation_id') <> 40 THEN
        RAISE EXCEPTION 'reward allocation consumed amount did not reconcile';
    END IF;
    IF (SELECT -sum(lp.amount) FROM ledger_postings AS lp
         JOIN ledger_accounts AS la ON la.id = lp.account_id
         WHERE la.code = 'SYS_REWARD_TREASURY') <> 60 THEN
        RAISE EXCEPTION 'reward treasury ledger balance did not reconcile';
    END IF;
    IF (SELECT healthy FROM mpt_reconciliation_state WHERE id = 1) THEN
        RAISE EXCEPTION 'new MPT reconciliation state must fail closed';
    END IF;
    IF to_regclass('integration_clients') IS NULL
       OR to_regclass('integration_api_keys') IS NULL THEN
        RAISE EXCEPTION 'integration authentication schema was not installed';
    END IF;
END;
\$\$;
SQL

expect_failure() {
    local label="$1"
    shift
    if "${psql_cmd[@]}" "$@"; then
        echo "FAIL: $label unexpectedly succeeded" >&2
        exit 1
    fi
    echo "PASS: $label was rejected"
}

expect_failure "unbalanced ledger transaction" -c "
BEGIN;
INSERT INTO ledger_transactions
    (id, idempotency_scope, idempotency_key, request_hash, transaction_type, description)
VALUES
    ('$unbalanced_tx', 'integration:test', 'unbalanced-transaction',
     decode(repeat('cd', 32), 'hex'), 'test', 'Must fail');
INSERT INTO ledger_postings (transaction_id, account_id, amount)
VALUES ('$unbalanced_tx', (SELECT id FROM ledger_accounts WHERE code = 'SYS_MPT_ISSUANCE'), 10);
COMMIT;
"

expect_failure "ledger transaction without postings" -c "
BEGIN;
INSERT INTO ledger_transactions
    (id, idempotency_scope, idempotency_key, request_hash, transaction_type, description)
VALUES
    ('$empty_tx', 'integration:test', 'empty-transaction',
     decode(repeat('ef', 32), 'hex'), 'test', 'Must fail');
COMMIT;
"

expect_failure "duplicate scoped idempotency key" -c "
BEGIN;
INSERT INTO ledger_transactions
    (idempotency_scope, idempotency_key, request_hash, transaction_type, description)
VALUES
    ('integration:test', 'valid-transaction',
     decode(repeat('11', 32), 'hex'), 'test', 'Must fail');
COMMIT;
"

expect_failure "UPDATE of ledger history" -c "
UPDATE ledger_postings SET amount = 5 WHERE transaction_id = '$valid_tx';
"

expect_failure "DELETE of ledger history" -c "
DELETE FROM ledger_postings WHERE transaction_id = '$valid_tx';
"

expect_failure "TRUNCATE of ledger history" -c "
TRUNCATE ledger_postings;
"

expect_failure "append posting after transaction commit" -c "
INSERT INTO ledger_postings (transaction_id, account_id, amount)
VALUES ('$valid_tx', (SELECT id FROM ledger_accounts WHERE code = 'SYS_MPT_ISSUANCE'), 1);
"

expect_failure "negative projected wallet balance" -c "
UPDATE wallet_balances SET balance = -1
WHERE wallet_id = '$wallet_id' AND bucket = 'purchased';
"

expect_failure "change immutable reward allocation identity" -c "
UPDATE reward_mpt_allocations SET allocated_amount = 101
WHERE id = '$reward_allocation_id';
"

expect_failure "delete immutable reward allocation movement" -c "
DELETE FROM reward_mpt_allocation_movements
WHERE ledger_transaction_id = '$reward_funding_tx';
"

expect_failure "reward allocation counter mismatch" -c "
UPDATE reward_mpt_allocations SET remaining_amount = 59
WHERE id = '$reward_allocation_id';
"

expect_failure "reward grant with non-earned counter-account" -c "
BEGIN;
INSERT INTO ledger_transactions
    (id, idempotency_scope, idempotency_key, request_hash, transaction_type, description)
VALUES
    ('$invalid_reward_grant_tx', 'integration:rewards', 'invalid-reward-grant',
     decode(repeat('23', 32), 'hex'), 'reward_grant', 'Must fail');
INSERT INTO ledger_postings (transaction_id, account_id, amount)
VALUES
    ('$invalid_reward_grant_tx', (SELECT id FROM ledger_accounts WHERE code = 'SYS_REWARD_TREASURY'), 10),
    ('$invalid_reward_grant_tx', (SELECT id FROM ledger_accounts WHERE code = 'SYS_REWARD_FUNDING'), -10);
INSERT INTO reward_mpt_allocation_movements
    (allocation_id, ledger_transaction_id, movement_type, amount)
VALUES
    ('$reward_allocation_id', '$invalid_reward_grant_tx', 'grant', 10);
COMMIT;
"

expect_failure "unfunded earned wallet credit" -c "
BEGIN;
INSERT INTO ledger_transactions
    (id, idempotency_scope, idempotency_key, request_hash, transaction_type, description)
VALUES
    ('$unfunded_earned_tx', 'integration:legacy', 'unfunded-earned-credit',
     decode(repeat('24', 32), 'hex'), 'legacy_reward', 'Must fail');
INSERT INTO ledger_postings (transaction_id, account_id, amount)
VALUES
    ('$unfunded_earned_tx', (SELECT id FROM ledger_accounts WHERE code = 'SYS_REWARD_EXPENSE'), 10),
    ('$unfunded_earned_tx', '$earned_account_id', -10);
COMMIT;
"


expect_failure "reject unknown fulfillment integration scope" -c "
INSERT INTO integration_api_keys (integration_id, secret_hash, scopes)
VALUES (
    '$integration_client_id',
    digest(convert_to('invalid-fulfillment-scope', 'UTF8'), 'sha256'),
    ARRAY['fulfillment:admin']::text[]
);
"

expect_failure "mutate immutable integration API key scopes" -c "
UPDATE integration_api_keys SET scopes = ARRAY['wallet:write']::text[]
WHERE id = '$integration_key_id';
"

expect_failure "delete immutable integration API key" -c "
DELETE FROM integration_api_keys WHERE id = '$integration_key_id';
"

expect_failure "update immutable purchase reservation identity" -c "
UPDATE wallet_purchase_reservations SET amount = 6 WHERE id = '$reservation_id';
"

expect_failure "delete immutable purchase reservation" -c "
DELETE FROM wallet_purchase_reservations WHERE id = '$reservation_id';
"

expect_failure "update immutable purchase reservation bucket allocation" -c "
UPDATE wallet_purchase_reservation_buckets SET amount = 6 WHERE reservation_id = '$reservation_id';
"

expect_failure "truncate purchase reservations" -c "
TRUNCATE wallet_purchase_reservations;
"

expect_failure "create concurrent active payment attempt for one order" -c "
INSERT INTO commerce_payment_attempts
    (id, order_id, provider, currency, amount, idempotency_scope,
     idempotency_key, request_hash)
VALUES
    ('00000000-0000-4000-8000-000000000082', '$commerce_order_id',
     'schema-test', 'BRL', 2580, 'order:$commerce_order_id',
     'payment-schema-test-2', digest(convert_to('payment-schema-test-2', 'UTF8'), 'sha256'));
"

expect_failure "rewrite immutable provider idempotency key" -c "
UPDATE commerce_payment_attempts
   SET provider_idempotency_key = 'mpt-replaced'
 WHERE id = '$payment_attempt_id';
"

expect_failure "rewrite immutable payment attempt amount" -c "
UPDATE commerce_payment_attempts SET amount = 1 WHERE id = '$payment_attempt_id';
"

expect_failure "invalid payment attempt state regression" -c "
UPDATE commerce_payment_attempts SET status = 'pending' WHERE id = '$payment_attempt_id';
"

expect_failure "replace immutable payment provider reference" -c "
UPDATE commerce_payment_attempts
   SET provider_reference = 'schema-provider-payment-02'
 WHERE id = '$payment_attempt_id';
"

expect_failure "insert payment event with mismatched provider" -c "
INSERT INTO commerce_payment_events
    (attempt_id, provider, provider_event_id, event_type, payload_hash, disposition)
VALUES
    ('$payment_attempt_id', 'other-provider', 'event-wrong-provider',
     'payment.processing', digest(convert_to('wrong-provider', 'UTF8'), 'sha256'), 'applied');
"

expect_failure "update immutable payment event" -c "
UPDATE commerce_payment_events SET event_type = 'payment.succeeded' WHERE id = '$payment_event_id';
"

expect_failure "delete immutable payment event" -c "
DELETE FROM commerce_payment_events WHERE id = '$payment_event_id';
"

expect_failure "truncate immutable payment events" -c "
TRUNCATE commerce_payment_events;
"

expect_failure "rewrite immutable fulfillment task identity" -c "
UPDATE commerce_fulfillment_tasks SET order_id = '00000000-0000-4000-8000-000000000091'
WHERE id = '$fulfillment_task_id';
"

expect_failure "delete durable fulfillment task" -c "
DELETE FROM commerce_fulfillment_tasks WHERE id = '$fulfillment_task_id';
"

expect_failure "truncate fulfillment task outbox" -c "
TRUNCATE commerce_fulfillment_tasks;
"

expect_failure "claim fulfillment task without lease metadata" -c "
UPDATE commerce_fulfillment_tasks SET status = 'processing'
WHERE id = '$fulfillment_task_id';
"

expect_failure "rewrite immutable commerce order total" -c "
UPDATE commerce_orders SET total_amount = 1 WHERE id = '$commerce_order_id';
"

expect_failure "rewrite immutable order line snapshot" -c "
UPDATE commerce_order_lines SET unit_amount = 1 WHERE order_id = '$commerce_order_id';
"

expect_failure "delete immutable order line snapshot" -c "
DELETE FROM commerce_order_lines WHERE order_id = '$commerce_order_id';
"

expect_failure "delete immutable commerce order" -c "
DELETE FROM commerce_orders WHERE id = '$commerce_order_id';
"

expect_failure "rewrite immutable catalog offer price" -c "
UPDATE catalog_offers SET amount = 1 WHERE id = '$catalog_offer_id';
"

expect_failure "delete immutable catalog product" -c "
DELETE FROM catalog_products WHERE id = '$catalog_product_id';
"

expect_failure "publish a second offer in the same currency" -c "
INSERT INTO catalog_offers (product_id, version, currency, amount, status)
VALUES ('$catalog_product_id', 2, 'BRL', 1590, 'published');
"

expect_failure "change immutable integration platform binding" -c "
UPDATE integration_clients SET platform = 'other-platform'
WHERE id = '$integration_client_id';
"

expect_failure "delete integration client with retained key history" -c "
DELETE FROM integration_clients WHERE id = '$integration_client_id';
"

expect_failure "treasury-backed earned credit without allocation movement" -c "
BEGIN;
INSERT INTO ledger_transactions
    (id, idempotency_scope, idempotency_key, request_hash, transaction_type, description)
VALUES
    ('$untracked_treasury_grant_tx', 'integration:legacy', 'untracked-treasury-grant',
     decode(repeat('25', 32), 'hex'), 'reward_grant', 'Must fail');
INSERT INTO ledger_postings (transaction_id, account_id, amount)
VALUES
    ('$untracked_treasury_grant_tx', (SELECT id FROM ledger_accounts WHERE code = 'SYS_REWARD_TREASURY'), 5),
    ('$untracked_treasury_grant_tx', '$earned_account_id', -5);
COMMIT;
"

echo "All PostgreSQL ledger, Rewards treasury, integration authentication, wallet reservation, catalog, commerce order, payment, and fulfillment outbox schema tests passed."
