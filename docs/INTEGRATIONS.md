# Platform Integrations

## 1. Integration model

MiPointSystem is platform-agnostic. A Discord bot, website or another application is a client of the Core, not a second financial backend.

~~~mermaid
flowchart LR
    DISCORD["Banco MisTer bot"] --> ADAPTER["Platform adapter"]
    WEBSITE["Web application"] --> ADAPTER
    OTHER["Other client"] --> ADAPTER
    ADAPTER --> API["MiPoint Core API"]
    API --> WALLET["Canonical wallet"]
    API --> LEDGER["Canonical ledger"]
~~~

The separate Banco MisTer Discord bot should own Discord commands, events, presentation and Discord-specific interaction. It must not own balance arithmetic, financial rules, ledger persistence or direct SQL access to MiPointSystem.

## 2. Identity mapping

An external account is represented by a platform identity linked to a canonical MiPoint user. The initial schema enforces uniqueness of the platform/external-user pair.

A safe linking flow must verify control of the external account, authenticate the integration, prevent identity takeover and record the verification event. The initial schema provides identity storage; the linking workflow and API are not yet available on main.

## 3. Integration credentials and scopes

The Core is intended to authenticate integrations with revocable credentials and least-privilege scopes. A credential should identify the integration, allowed platform context and authorized operations. Secrets must be stored in a non-recoverable form where feasible, shown only at creation, and revocable.

No public API-key creation, rotation or authentication endpoint exists on current main. Credential issuance is intended to remain a trusted administrative/bootstrap operation until a reviewed administration model exists.

Potential scope families include identity read/write, wallet read/write, rewards funding/granting, payments write, catalog read and order create/read. The exact production scope model must be based on implemented authorization checks, not merely a list in documentation.

## 4. Integration request path

~~~mermaid
sequenceDiagram
    participant P as Platform client
    participant C as MiPoint Core
    participant I as Identity resolver
    participant W as Wallet service
    P->>C: Request with integration credential
    C->>C: Authenticate integration
    C->>C: Check scope and platform context
    C->>I: Resolve verified external identity
    I-->>C: Canonical MiPoint user
    C->>W: Execute authorized domain command
    W-->>C: Canonical result
    C-->>P: Response
~~~

## 5. Client responsibilities

Clients may:

- Present balances and transaction history returned by the Core.
- Collect user intent and submit validated commands.
- Handle platform-specific identity verification.
- Display pending/completed/failed states.
- Retry safe requests using the same idempotency key.

Clients must not:

- Calculate or persist authoritative balances.
- Mint, burn, transfer or debit MPT locally.
- Decide whether a payment is settled.
- Mark an order paid based only on a client callback.
- Bypass Core scopes or connect directly to the Core database.

## 6. Versioning and compatibility

Breaking API changes require a versioning and migration strategy. Additive fields should be documented with compatibility expectations. Clients should tolerate unknown response fields and handle stable error codes rather than parsing human-readable messages.
