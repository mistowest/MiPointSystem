# Decision Register

This register captures confirmed project constraints and separates them from unresolved choices. It is a concise decision record, not a substitute for a formal ADR when a decision needs rationale, alternatives and migration planning.

## Confirmed decisions

| Area | Decision | Implementation status on main |
|---|---|---|
| Core boundary | MiPointSystem is platform-agnostic and owns canonical identity, wallet and accounting state. | Architectural direction; initial service/schema exist. |
| Identity | A person has one global MiPoint user and one wallet; platform identities map to that user. | Uniqueness and foreign-key constraints exist. Provisioning/linking workflows do not. |
| Amount representation | MPT uses integer amounts; never floating point. | BIGINT columns in initial schema. |
| Accounting | Ledger is the accounting source of truth; wallet balances are projections. | Initial tables exist; posting service and projection maintenance do not. |
| Purchase spending | Consume promotional first, then earned, then purchased. | Policy agreed; not enforced by main services. |
| Purchase reservations | Reserve atomically; default TTL is two minutes; commit only on confirmed completion; release on failure/cancellation/expiry. | Policy agreed; reservation service/table not present on main. |
| Rewards budget | 7% of eligible net purchases after fees, refunds and chargebacks. | Policy agreed; Treasury/grant service not present on main. |
| Rewards separation | Rewards must not write directly to the Core ledger; deficits block new distributions. | Policy agreed; enforcement not present on main. |
| Platform clients | Clients call the Core and must not mutate balances or access its database. | Boundary documented; public integration API not present on main. |

## Decisions intentionally unresolved

The documentation must not invent these values or authorities:

- Numeric per-reward and daily distribution limits.
- Reward eligibility rules and approval authority.
- Administrative roles and separation-of-duties matrix.
- Refund, chargeback and disputed-payment accounting policy beyond the stated net-budget treatment.
- Transfer policy, bucket expiration and any conversion between buckets.
- Product publication permissions and fulfillment/entitlement ownership.
- Production retention periods, audit access policy and incident escalation ownership.

Until resolved and implemented, corresponding write operations must remain unavailable or explicitly disabled.

## Updating this register

For a new material decision, record the exact rule, rationale, alternatives considered, affected schema/API, rollout and compatibility implications. Link the relevant ADR or implementation pull request. Do not describe a proposal as confirmed merely because it appears in an open Draft pull request.
