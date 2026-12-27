# MiPoint Rewards

## 1. Purpose

MiPoint Rewards is the planned mechanism for funding and distributing eligible earned MiPoints. It is a distinct domain from the core ledger: Rewards decides whether a grant is eligible under policy, while the Core ledger records the resulting financial movement.

No Rewards service or public Rewards endpoint is available on current main.

## 2. Funding policy

The project's defined Rewards budget is 7% of eligible net purchases. The calculation is based on purchase value after applicable provider fees, refunds and chargebacks are accounted for. This is a budget rule, not permission to mint credits without a funded and reconciled source.

~~~mermaid
flowchart TD
    SALES["Eligible purchase volume"] --> FEES["Subtract provider fees"]
    FEES --> REFUNDS["Subtract refunds"]
    REFUNDS --> CHARGEBACKS["Subtract chargebacks"]
    CHARGEBACKS --> NET["Eligible net base"]
    NET --> RATE["Apply 7% budget rate"]
    RATE --> TREASURY["Rewards budget / Treasury"]
    TREASURY --> LIMITS["Per-grant and daily limits"]
    LIMITS --> GRANT["Approved Rewards grant"]
    GRANT --> CORE["Core ledger posting"]
~~~

The accounting treatment, currency conversion and timing of the 7% calculation must be consistent with the project's approved financial policy. A grant must not be made from an unfunded or negative Rewards budget.

## 3. Treasury separation

Rewards Treasury is logically separate from user wallets and from the service that evaluates reward eligibility. Rewards must not write directly to the Core ledger. It should request an authorized Core operation, and the Core remains responsible for the authoritative posting.

~~~mermaid
flowchart LR
    PURCHASES["Settled eligible purchases"] --> CALC["Rewards budget calculation"]
    CALC --> TREASURY["Rewards Treasury"]
    REQUEST["Reward eligibility request"] --> POLICY["Rewards policy and limits"]
    TREASURY --> POLICY
    POLICY -->|approved and funded| GRANT["Grant request"]
    GRANT --> CORE["MiPoint Core"]
    CORE --> LEDGER["Ledger posting"]
    LEDGER --> WALLET["Earned bucket projection"]
~~~

## 4. Safety controls

The agreed design includes:

- Separate logical Treasury accounting.
- A 7% budget based on eligible net purchases.
- Per-reward and daily distribution limits.
- No new distributions while Treasury has a deficit.
- No direct ledger writes from the Rewards subsystem.
- Auditable grant references and idempotent grant requests.

Exact numerical per-grant and daily limits, reward eligibility rules, and administrative approval policies must be explicitly configured and approved; this document does not invent those values.

## 5. Grant lifecycle

A future grant flow should validate the reward rule, available budget, limits, beneficiary identity and idempotency key before requesting the Core posting. Rejected or duplicated grants must not move funds. A successful grant should be traceable from its policy decision through the Core ledger transaction.

## 6. Current implementation status

The 7% budget policy and architectural separation are project decisions. Rewards tables, Treasury accounting, grant APIs, limits enforcement, worker processing and ledger integration are not available on current main.
