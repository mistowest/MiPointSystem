#!/usr/bin/env bash
set -Eeuo pipefail

: "${TEST_DATABASE_URL:?TEST_DATABASE_URL must point to an empty PostgreSQL database}"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
psql_cmd=(psql "$TEST_DATABASE_URL" -X -v ON_ERROR_STOP=1)

"${psql_cmd[@]}" -f "$root/migrations/0001_initial_schema.sql"
"${psql_cmd[@]}" -f "$root/migrations/0002_ledger_invariants.sql"

user_id="00000000-0000-4000-8000-000000000001"
wallet_id="00000000-0000-4000-8000-000000000002"
account_id="00000000-0000-4000-8000-000000000003"
valid_tx="00000000-0000-4000-8000-000000000010"
unbalanced_tx="00000000-0000-4000-8000-000000000011"
empty_tx="00000000-0000-4000-8000-000000000012"

"${psql_cmd[@]}" <<SQL
INSERT INTO users (id) VALUES ('$user_id');
INSERT INTO wallets (id, user_id) VALUES ('$wallet_id', '$user_id');
INSERT INTO ledger_accounts (id, code, name, account_type, owner_wallet_id, bucket)
VALUES ('$account_id', 'TEST_WALLET_PURCHASED', 'Test purchased wallet liability',
        'liability', '$wallet_id', 'purchased');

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
VALUES ('$wallet_id', 'purchased', '$account_id', 100);
COMMIT;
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

echo "All PostgreSQL ledger invariant tests passed."
