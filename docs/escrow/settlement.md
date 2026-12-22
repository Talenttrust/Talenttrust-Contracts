# Escrow Settlement Token Flow

This document details the design, life cycle, and security model of the on-chain settlement token transfers implemented for the TalentTrust Escrow contract.

## Overview

Historically, the Escrow contract only tracked milestone funding state using integer counters, without performing real on-chain token moves. This implementation updates the contract lifecycle to wire a configurable Stellar Asset Contract (SAC) token. 

All funds deposited are held directly in the contract address, and payouts (releases, refunds, and dispute resolutions) move these real token balances atomically with the contract state updates.

---

## Token Flow Lifecycle

### 1. Escrow Creation & Token Selection
- **Per-Escrow Token**: There is no contract-wide token configuration. The creator passes the settlement token address (`token: Address`) to `create_contract`, `create_contract_with_review`, `create_contract_sequential`, `create_and_fund`, or `create_stream`. The chosen address is stored on the `EscrowContract` record (`EscrowContract.token`).
- **Optional Allowlist**: The admin can allowlist tokens with `set_token_allowed(token, allowed)` and enforce the list with `set_allowlist_enabled(true)`. When enabled, `build_escrow` rejects unlisted tokens (and the escrow contract's own address) with `EscrowError::InvalidParties`.
- **Solvency Accounting**: Obligations are tracked per token in `DataKey::Liability(token)`. Transfers use the internal `transfer_checked` helper, which requires the contract's balance delta to equal the requested amount (`EscrowError::TransferAmountMismatch`), protecting against fee-on-transfer or misreporting tokens.

```mermaid
sequenceDiagram
    participant Creator
    participant EscrowContract
    Creator->>EscrowContract: create_contract(client, freelancer, token_addr, milestones)
    Note over EscrowContract: Persist EscrowContract including token field
```

### 2. Deposit Funds
- **Action**: Client calls `deposit_funds(contract_id, caller, amount)`.
- **Validation**: Verifies that the caller is indeed the client and validates the amount.
- **Token Transfer**: Pulls the specified amount of the escrow's stored `token` from the client's wallet to the Escrow contract's address via `transfer_checked` (`token::Client::transfer` followed by a balance-delta check).
- **Safety**: `client.require_auth()` ensures only the legitimate client can authorize the transfer.

```mermaid
sequenceDiagram
    participant Client
    participant EscrowContract
    participant SAC Token
    Client->>EscrowContract: deposit_funds(contract_id, client, amount)
    EscrowContract->>SAC Token: transfer(from: client, to: escrow, amount)
    Note over EscrowContract: Update funded_amount & total_deposited
```

### 3. Milestone Release
- **Action**: Authorized party (e.g. client) calls `release_milestone(contract_id, milestone_index, caller)`.
- **Validation**: Verifies that the milestone is approved, funded, and not already released or refunded.
- **Token Transfer**: Pushes the milestone amount (net of the protocol fee) of the escrow's stored `token` from the contract address to the freelancer via `transfer_checked`.
- **Error Handling**: Fails with `InsufficientEscrowBalance` if the contract does not hold enough tokens.

```mermaid
sequenceDiagram
    participant EscrowContract
    participant Freelancer
    participant SAC Token
    EscrowContract->>SAC Token: transfer(from: escrow, to: freelancer, amount)
    Note over EscrowContract: Update released_amount
```

### 4. Refund and Cancellation Paths
Unreleased funds are returned through dedicated lifecycle entrypoints rather than a single bulk refund. Each moves the escrow's stored `token` back to the funders (the client unless sponsors contributed via `deposit_from`) using `transfer_checked` and updates `refunded_amount` / `funded_amount`:

- **`cancel_contract(contract_id)`** — the client cancels a `Created` or `Funded` escrow and recovers unreleased funds, except funds backing milestones the freelancer already submitted (those stay in escrow, claimable via `claim_milestone` after the review window).
- **`reclaim_overdue(contract_id, milestone_index)`** — the client reclaims the unpaid amount of a milestone whose agreed due date passed without a submission; refunded to the funders, and the escrow closes as `Cancelled` once nothing is outstanding.
- **`expire_unfunded(contract_id)`** — anyone may expire a still-`Created` escrow after its funding deadline; any partial deposits are refunded to their funders and the escrow becomes `Cancelled`.
- **`withdraw_deposit(contract_id, funder, amount)`** — a funder withdraws part or all of their own deposit while the escrow is still `Created`.

```mermaid
sequenceDiagram
    participant EscrowContract
    participant Funder
    participant SAC Token
    EscrowContract->>SAC Token: transfer_checked(from: escrow, to: funder, refund_amount)
    Note over EscrowContract: Update refunded_amount / funded_amount and per-token Liability
```

### 5. Dispute Resolution
- **Action**: Arbiter calls `resolve_dispute(contract_id, caller, resolution)`.
- **Validation**: Verifies caller is the arbiter and contract is in `Disputed` status.
- **Token Transfer**: Calculates payouts for both client and freelancer according to the resolution. Performs transfers atomically:
  - Transfers `freelancer_payout` to the freelancer.
  - Transfers `client_payout` to the client.
- **Error Handling**: Verifies the escrow balance before executing transfers, failing with `InsufficientEscrowBalance` if insufficient.

### 6. Two-Party Mutual Settlement & Proposal Expiry
- **Propose**: Either party (`client` or `freelancer`) may call `propose_settlement(id, proposer, freelancer_amount)` on a `Created`, `Funded`, or `Disputed` escrow. This stores a `SettlementProposal { proposer, freelancer_amount, created_at }` and replaces any earlier proposal (including an expired one).
- **Validity Window**: A proposal is valid for `SETTLEMENT_VALID_SECS` (7 days = `604_800` seconds) from `created_at`.
  - `accept_settlement` succeeds up to and including `created_at + SETTLEMENT_VALID_SECS`.
  - After `created_at + SETTLEMENT_VALID_SECS`, `accept_settlement` fails with `EscrowError::SettlementMismatch` (`48`).
- **Reading & Withdrawing Expired Proposals**:
  - `get_settlement(id)` still returns the stored `SettlementProposal` after expiry; callers should check `now <= proposal.created_at + SETTLEMENT_VALID_SECS`.
  - `withdraw_settlement(id, proposer)` continues to work on expired proposals, and either party may overwrite an expired proposal by calling `propose_settlement`.

---

## Threat Model & Security Mitigations

| Threat | Mitigation |
|--------|------------|
| **Unauthorized Payouts / Theft** | Every transfer from the client's wallet requires explicit cryptographic authorization via `.require_auth()`. Contract-held payouts (release/refund/dispute) are strictly gated by access control roles stored in contract state. |
| **Double Payouts / Reentrancy** | Milestone state transitions are locked with boolean flags (`released` and `refunded`). Any attempt to release or refund a milestone twice will panic early. |
| **Fund Lock-up / Under-funded Transfers** | Added `InsufficientEscrowBalance` check to ensure the contract fails loudly before attempting to transfer more than its balance, keeping the state intact. |
| **Arithmetic Overflow/Underflow** | All balance calculations use safe arithmetic wrappers (`safe_add_amounts`, `safe_subtract_amounts`) preventing overflow exploits. |
