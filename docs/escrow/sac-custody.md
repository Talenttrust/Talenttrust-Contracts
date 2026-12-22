# SAC Custody and Settlement-Token Lifecycle

This document describes the custody model for the TalentTrust Escrow contract: which
entrypoint moves funds in which direction, the one-token-per-escrow assumption, where
accrued protocol fees reside until withdrawn, and the accounting invariant that
integrators and auditors can rely on.

Cross-check source: [`contracts/escrow/src/lib.rs`](../../contracts/escrow/src/lib.rs)

## One-Token-per-Escrow Assumption

Each escrow record custodies **exactly one** Stellar Asset Contract (SAC) token, and the
token is chosen per escrow. The creator passes the `token: Address` argument to
`create_contract`, `create_contract_with_review`, `create_contract_sequential`,
`create_and_fund`, or `create_stream`, and the address is persisted on the escrow record
(`EscrowContract.token`) at creation. There is no contract-wide settlement token: one
deployed escrow contract may hold escrows in different tokens, with each escrow's
milestone amounts denominated in stroops of that escrow's token.

## New: Claimable Payout Fallback

When a token transfer fails (e.g., the recipient's address is blocked or the token contract
rejects the transfer), the contract now credits the intended recipient's **claimable balance**
instead of reverting the entire payout operation. This ensures that one blocked recipient
cannot freeze other payouts or the entire escrow lifecycle.

### Data Key

- **`DataKey::Claimable(recipient, token)`** — Stores the outstanding claimable credit for a
  recipient of a token. The value is the number of stroops the recipient can claim once the
  transfer restriction is removed.

### Claimable Balance Accounting

Claimable credits are covered by the escrow's `DataKey::Liability(token)` counter. A failed
payout leaves the recipient's amount in the token liability (the escrow-side debit of the
payout is offset, so the liability still covers the unclaimed credit). `claim_funds`
decreases the liability by the amount actually paid once the transfer finally succeeds.
Because the credit is always covered by liability, `sweep_surplus` can never take it.

## Entrypoint Fund-Flow Map

| Entrypoint | Source | Destination | Amount |
|---|---|---|---|
| `create_contract` (and other creation entrypoints) | — | — | No transfer; persists the escrow record including the creator-chosen SAC `token` address (checked against the optional allowlist). |
| `deposit_funds` | Client wallet | Escrow contract address | Exact `amount` argument (must equal total unfunded milestones). |
| `release_milestone` | Escrow contract address | Freelancer wallet | `milestone.amount − protocol_fee`; fee is retained inside the escrow contract. |
| `refund_funders` | Escrow contract address | Funders' wallets | Pro-rata share of held funds. |
| `cancel_contract` | Escrow contract address | Client wallet | All funded-but-unreleased amounts returned (except milestone-backed funds). |
| `withdraw_protocol_fees` | Escrow contract address | Protocol treasury | Accumulated fee balance. |
| `release_milestone` / `refund_funders` / `cancel_contract` / `resolve_dispute` / `emergency_withdraw` / `accept_settlement` | Escrow contract address | Recipient wallet **or** claimable credit | Contract-to-recipient payouts use `try_transfer`; on failure the amount is credited to `DataKey::Claimable(recipient, token)` instead of reverting. |
| `claim_funds(recipient, token)` | Escrow contract address | Recipient wallet | Pays the recipient's outstanding claimable credit (PAUSE_RELEASE-gated); returns the amount paid, or `0` when nothing is claimable or the retry still fails. |
| `get_claimable(recipient, token)` | — | — | Read-only: returns the outstanding claimable credit for a `(recipient, token)` pair, `0` if none. |

## Per-Escrow Token Selection

There is no contract-wide token-binding step. Each escrow stores the token address chosen
by its creator:

- All creation entrypoints (`create_contract`, `create_contract_with_review`,
  `create_contract_sequential`, `create_and_fund`, `create_stream`) take a
  `token: Address` argument and persist it on the `EscrowContract` record.
- When the admin has enabled the optional token allowlist, `build_escrow` rejects tokens
  that are not allowlisted (`EscrowError::InvalidParties`). See
  [Admin Token Allowlist](#admin-token-allowlist) below.
- Allowlist changes only affect new escrows; existing escrows keep using their stored
  token.

### Reentrancy Mitigation

All downstream money-flow entrypoints (`deposit_funds`, `release_milestone`,
`cancel_contract`, `refund_funders`, `claim_funds`) follow strict
**state-before-transfer** (Checks-Effects-Interactions) ordering: contract state
is finalized *before* any `token::Client::transfer` call. A malicious token
contract that re-enters the escrow during a transfer will observe the
already-mutated state and cannot double-spend or front-run the operation.

Every fund-moving entrypoint loads the escrow record and uses its stored `token` field.
Transfers go through the internal `transfer_checked` helper, which verifies that the
contract's balance delta matches the requested amount exactly and returns
`EscrowError::TransferAmountMismatch` otherwise (protecting against fee-on-transfer,
rebasing, or misreporting tokens). Obligations are tracked per token in
`DataKey::Liability(token)`.

## Deposit (`deposit_funds`)

```
Client wallet ──[SAC transfer]──► Escrow contract address
```

1. Validates `amount > 0`, contract exists, caller is the client, and contract is in
   `Created` status.
2. Calls `transfer_checked` with the escrow's stored `token` (`token::Client::transfer`
   plus a balance-delta check) — the SAC deducts from the client's on-chain balance and
   credits the escrow contract address, and the contract's liability for that token is
   increased.
3. Updates `contract.funded_amount += amount` and `contract.total_deposited += amount`.
4. Transitions status to `Funded` once `funded_amount >= sum(milestones)`.

The contract address itself holds the balance; there is no separate vault or sub-account.

## Milestone Release (`release_milestone`)

```
Escrow contract address ──[SAC transfer, net of fee]──► Freelancer wallet
```

1. Validates: contract is `Funded`, milestone not already released or refunded,
   caller has the required `ReleaseAuthorization` role, approvals are satisfied.
2. Computes `fee = milestone.amount × fee_bps / 10 000`.
3. Transfers `milestone.amount − fee` from the escrow address to the freelancer.
4. Updates `contract.released_amount += amount paid`.
5. Emits `release` event.

### Fallback: Failed Transfer → Claimable Balance

The contract pays recipients through the internal `transfer_payout` helper, which uses
`token::Client::try_transfer`. If the recipient cannot receive (deactivated account or a
missing trustline on a Stellar asset, etc.) the payout does not revert:

1. The contract **credits** `DataKey::Claimable(recipient, token)` with the unpaid amount.
2. The amount stays in the token liability so it is never treated as surplus.
3. A versioned event `(1, "claimable")` with a `ClaimableEvent { recipient, token, amount }`
   payload is emitted.
4. The escrow **continues operating** — other milestones, payees and the escrow lifecycle
   proceed normally.

Successful transfers keep the `TransferAmountMismatch` balance-delta check. The recipient
later collects the credit by calling `claim_funds(recipient, token)` once the transfer
restriction is removed.

## Payout Helper (`transfer_payout`)

Every contract-to-recipient payout — `pay_out_with_fee` (protocol fee and freelancer side),
`distribute` (team split), `refund_funders`, `refund_funders_shrink`, and the bond returns in
`resolve_dispute`, `emergency_withdraw` and `accept_settlement` — transfers through the
internal `transfer_payout` helper:

1. Calls `token::Client::try_transfer(contract, recipient, amount)`.
2. **On success**: verifies the contract balance moved by exactly `amount`
   (`TransferAmountMismatch` otherwise) — normal-token behavior is unchanged.
3. **On failure**: credits the recipient's claimable credit instead of reverting. The amount
   remains in the token liability; a credit is only recorded once per payout amount.

## Refund Funders (`refund_funders`)

```
Escrow contract address ──[SAC transfer]──► Funders' wallets
```

1. Validates `amount > 0` and that the escrow has sufficient held funds.
2. Refunds funders their pro-rata share of the held balance.
3. Updates `contract.refunded_amount` and `contract.funded_amount` accordingly.
4. If a funder's transfer fails, the contract attempts to credit their claimable balance
   instead of reverting the entire refund operation.

The contract address holds the funded balance; refunds are sent directly to each funder's
address.

## Claim Funds (`claim_funds(recipient, token)`)

```
Recipient ──[claim_funds(recipient, token)]──► Escrow contract address
```

1. Gated by `PAUSE_RELEASE`; requires `recipient.require_auth()`.
2. Reads the outstanding credit from `DataKey::Claimable(recipient, token)`.
3. If nothing is outstanding, returns `0`.
4. Retries `token::Client::try_transfer(contract, recipient, amount)`.
5. **On success**: clears the stored credit, decreases the liability by `amount`, and returns
   the amount paid.
6. **On failure**: preserves the credit and returns `0` so the recipient can retry later; the
   liability is unchanged.

A successful claim pays the credit exactly once; a second call finds nothing outstanding and
returns `0`.

**Key behaviors:**
- `get_liability` includes unclaimed credits, and `sweep_surplus` never takes funds reserved
  for claimable recipients.
- Only the `recipient` must authorize; the credit is keyed by `(recipient, token)`.

## Get Liability (`get_liability(token)`)

**Formula**: for each token, `DataKey::Liability(token)` (read via `get_liability(token)`)
aggregates that token's obligations — held milestone balances, claimable balances, and
protocol fee accumulations. The contract is solvent for a token when its balance of that
token is at least that token's liability. This ensures that auditors and integrators can
verify the contract's solvency at any time.
Returns the per-token `DataKey::Liability(token)` counter: the total amount the contract still
owes to live escrows and to unclaimed claimable credits.
Unclaimed credits remain part of this counter — a failed payout leaves the recipient's amount
in the liability (offset against the escrow-side debit) until `claim_funds` pays it out.
Auditors can therefore rely on `token.balance(contract) >= get_liability(token)` at all times.

## Sweep Surplus (`sweep_surplus`)

Admin-only: transfers `balance − liability` (the surplus above aggregate liabilities) to a
chosen address. Because unclaimed credits are part of the liability, `sweep_surplus` can
never take funds reserved for a claimable recipient; when the entire balance is owed it
returns `NoSurplus`.

## Normal Token Transfer Behavior

All existing token transfer logic (`release_milestone`, `refund_funders`, `cancel_contract`)
behaves as before when transfers succeed. The claimable fallback is only activated when
`try_transfer` fails.

## Events

The claimable fallback emits one structured, versioned event:

- `(1, "claimable")` → `ClaimableEvent { recipient, token, amount }` — emitted whenever a
  failed payout is recorded as a claimable credit. It carries two topics (the schema version
  and `"claimable"`); the payload holds the recipient, token and amount.


---

## Admin Token Allowlist

To prevent non-token contracts or malicious tokens from being used in production
deployments, the escrow contract provides an opt-in, admin-controlled token allowlist:

- **`set_token_allowed(token, allowed)`** (admin-only): Adds or removes `token` in
  persistent storage (`DataKey::AllowedToken(Address)`) with TTL extension. Rejects
  allowlisting the escrow contract's own address (`InvalidParties`). Emits
  `("tok_allow",) -> (token, allowed)`.
- **`is_token_allowed(token)`**: Read-only check returning whether `token` is currently
  allowlisted (`false` if unset).
- **`set_allowlist_enabled(enabled)`** (admin-only): Enables or disables allowlist
  enforcement (`DataKey::AllowlistEnabled`, `false` by default). Emits
  `("allowlist",) -> enabled`.
- **`is_allowlist_enabled()`**: Read-only check returning whether allowlist enforcement
  is active.

### Enforcement & Existing Escrows

- While disabled (default), `build_escrow` preserves existing behavior and accepts any
  token address other than the escrow contract itself.
- Once enabled, `build_escrow` — and therefore all creation paths (`create_contract`,
  `create_contract_with_review`, `create_contract_sequential`, `create_and_fund`, and
  `create_stream`) — rejects unlisted tokens with `EscrowError::InvalidParties`.
- Removing a token from the allowlist only blocks *new* escrow creation; existing
  escrows using that token continue to deposit, release, cancel, and settle normally.
Existing events (`release`, `dispute`, `resolved`, `cancel`, `deposit`) continue to work
unchanged. The `claimable` event is emitted in addition to any other relevant events.
