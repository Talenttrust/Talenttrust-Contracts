# Settlement Storage Layout and TTL Policy

This document describes the persistent storage layout for settlement-related state
in the TalentTrust Escrow contract: the per-escrow token address, per-token liability
accounting, the optional token allowlist, the protocol fee configuration, and the
accumulated fee balance.

**Source of truth:** [`contracts/escrow/src/types.rs`](../../contracts/escrow/src/types.rs)
(DataKey enum), [`contracts/escrow/src/lib.rs`](../../contracts/escrow/src/lib.rs)
(read/write helpers and entrypoints),
[`contracts/escrow/src/governance.rs`](../../contracts/escrow/src/governance.rs)
(fee configuration).

**Related docs:** [`sac-custody.md`](./sac-custody.md) for the full custody model,
[`protocol-fees.md`](./protocol-fees.md) for the fee lifecycle,
[`state-persistence.md`](./state-persistence.md) for the full key map.

---

## Keys, Types, and Access Patterns

### Per-Escrow Token (`EscrowContract.token`)

There is **no contract-wide settlement token key**. The token address is a field of each
stored escrow record (`DataKey::Contract(id)` / `DataKey::ContractV(id)`), chosen by the
escrow creator at creation time and passed as the `token: Address` argument to
`create_contract`, `create_contract_with_review`, `create_contract_sequential`,
`create_and_fund`, or `create_stream`.

Every fund-moving entrypoint loads the escrow via the internal `load` helper and reads
`escrow.token` from that record; missing escrow ids fail with `ContractNotFound` (or
`EscrowCompacted` for compacted records). Transfers use the internal `transfer_checked`
helper, which compares the contract's token balance before and after the transfer and
returns `EscrowError::TransferAmountMismatch` unless the delta equals the requested amount.

### `DataKey::Liability(token: Address)`

| Property | Value |
|---|---|
| **Key** | `DataKey::Liability(token)` — per-token payload |
| **Type** | `i128` |
| **Storage class** | `persistent()` |
| **Written by** | internal `set_liability` (via `add_liability` / `sub_liability`) on every deposit, release, refund, and claimable-balance movement |
| **Read by** | `get_liability(token)`, `sweep_surplus(token, to)`, `assert_solvent` (test/debug only), and the liability helpers |
| **TTL bump on write** | Yes — `set_liability` extends TTL (`PERSISTENT_TTL_THRESHOLD`, `PERSISTENT_TTL_EXTEND`) |
| **TTL bump on read** | None (reads return `0` when unset) |

### `DataKey::AllowedToken(token: Address)` and `DataKey::AllowlistEnabled`

| Property | Value |
|---|---|
| **Key** | `DataKey::AllowedToken(token)` (persistent), `DataKey::AllowlistEnabled` (instance) |
| **Type** | `bool` / `bool` |
| **Written by** | `set_token_allowed(token, allowed)` (admin-only; extends TTL, rejects the escrow contract's own address with `InvalidParties`), `set_allowlist_enabled(enabled)` (admin-only; bumps instance TTL) |
| **Read by** | `is_token_allowed(token)`, `is_allowlist_enabled()`, and `build_escrow` on all creation paths |
| **Defaults** | `false` (token not allowlisted; allowlist disabled) |

When allowlist enforcement is enabled, `build_escrow` rejects unlisted tokens with
`EscrowError::InvalidParties`. Removing a token from the allowlist affects only new
escrows; existing escrows keep settling with their stored token.

### `DataKey::ProtocolFeeBps`

| Property | Value |
|---|---|
| **Key** | `DataKey::ProtocolFeeBps` (bare enum variant) |
| **Type** | `u32` |
| **Storage class** | `persistent()` |
| **Written by** | `set_protocol_fee_bps`, `set_governed_params` |
| **Read by** | `get_protocol_fee_bps`, `read_protocol_fee_bps` (internal, used by `release_milestone`) |
| **TTL bump on write** | None |
| **TTL bump on read** | None |

Defaults to `0` (fee disabled) when unset. Must be ≤ 10 000 bps (100 %).

### `DataKey::AccumulatedProtocolFees`

| Property | Value |
|---|---|
| **Key** | `DataKey::AccumulatedProtocolFees` (bare enum variant) |
| **Type** | `i128` |
| **Storage class** | `persistent()` |
| **Written by** | `release_milestone` (incremented), `withdraw_protocol_fees` (decremented) |
| **Read by** | `get_accumulated_protocol_fees`, `release_milestone` (internal balance check) |
| **TTL bump on write** | `withdraw_protocol_fees` extends TTL; `release_milestone` does **not** |
| **TTL bump on read** | `get_accumulated_protocol_fees` does **not** extend TTL |

The only code path that explicitly bumps TTL for this key is
`withdraw_protocol_fees`:

```rust
env.storage().persistent().extend_ttl(
    &DataKey::AccumulatedProtocolFees,
    ttl::PERSISTENT_BUMP_THRESHOLD,   // 120 960 ledgers (~7 days)
    ttl::PERSISTENT_TTL_LEDGERS,      // 518 400 ledgers (~30 days)
);
```

The regular accrual path in `release_milestone` uses a bare `set`:

```rust
env.storage().persistent().set(
    &DataKey::AccumulatedProtocolFees,
    &(accumulated_fees + protocol_fee),
);
```

### `DataKey::Admin`

| Property | Value |
|---|---|
| **Key** | `DataKey::Admin` (bare enum variant) |
| **Type** | `Address` |
| **Storage class** | `persistent()` |
| **Written by** | `initialize`, `accept_admin_impl` |
| **Read by** | All admin-gated entrypoints |
| **TTL bump on write** | None |
| **TTL bump on read** | None |

The admin address controls fee configuration, emergency controls, and fee
withdrawal. Admin rotation follows a two-step timelock pattern.

---

## TTL and Bump Strategy Summary

### Persistent keys without explicit TTL management

`ProtocolFeeBps`, `NextContractId`, `Initialized`, `Paused`,
`Emergency`, `Admin`, `GovernedParameters`, and `ReadinessChecklist` are
written with `env.storage().persistent().set(...)` and **never** have their TTL
explicitly extended on read or write (except `NextContractId` which is extended
via `extend_next_contract_id_ttl`).

These keys depend on Soroban's default persistent-entry TTL. If the contract
goes unused for longer than that default TTL, these entries could be evicted,
making the corresponding configuration unreadable until it is re-written.

| Key | Bump on write | Bump on read |
|---|---|---|
| `ProtocolFeeBps` | — | — |
| `AccumulatedProtocolFees` | Only in `withdraw_protocol_fees` | — |
| `Admin` | — | — |
| `GovernedParameters` | — | — |
| `ReadinessChecklist` | — | — |

### Persistent keys with explicit TTL management

`Contract(id)` and its paired milestone vector `(Contract(id), "milestones")` are
explicitly managed via `extend_contract_ttl` and `extend_milestone_ttl` (30-day
TTL, 7-day bump threshold). `NextContractId` is extended via
`extend_next_contract_id_ttl` on every `create_contract` call. `Liability(token)`
and `AllowedToken(token)` are extended by `set_liability` and `set_token_allowed`
respectively on every write.

See [`ttl.rs`](../../contracts/escrow/src/ttl.rs) for the full set of TTL
constants and helpers.

### Transient keys

Approvals (`DataKey::MilestoneApprovals`) and client migrations
(`DataKey::PendingClientMigration`) live in `temporary()` storage with
fixed TTL — see [`storage-ttl.md`](./storage-ttl.md).

---

## Cross-Reference: Per-Escrow Token Usage

Every entrypoint that moves funds resolves the token from the escrow record it loads
(`escrow.token`), never from a contract-wide key, and transfers through `transfer_checked`:

| Entrypoint | Token source | Transfer path |
|---|---|---|
| `deposit_funds` / `deposit_from` | `escrow.token` | `transfer_checked` from funder to contract; increases `Liability(token)` |
| `release_milestone` | `escrow.token` | `transfer_checked` contract → freelancer (net of protocol fee); decreases `Liability(token)` |
| `withdraw_deposit` | `escrow.token` | `transfer_checked` contract → funder; decreases `Liability(token)` |
| `cancel_contract` | `escrow.token` | internal `refund_funders` → `transfer_checked` to each funder's pro-rata share |
| `reclaim_overdue` | `escrow.token` | internal `refund_funders` → `transfer_checked` to funders |
| `expire_unfunded` | `escrow.token` | internal `refund_funders` → `transfer_checked` to funders |
| `sweep_surplus(token, to)` | explicit `token` argument | `transfer_checked` of balance above `Liability(token)` |

Each entrypoint first validates the escrow's status and the caller's role; a missing escrow
id fails in `load` with `ContractNotFound` (or `EscrowCompacted`), and a balance-delta
mismatch fails with `EscrowError::TransferAmountMismatch`.

---

## Eviction Risk and Remediation

Because `ProtocolFeeBps` and `AccumulatedProtocolFees` are not always explicitly
TTL-bumped (the accrual path in `release_milestone` uses a bare `set`), they are at risk of
eviction if the contract goes unused for an extended period (Soroban's default persistent
TTL). The `AccumulatedProtocolFees` key is partially protected by the explicit bump in
`withdraw_protocol_fees`.

A future improvement should add TTL extension to the `AccumulatedProtocolFees` write in
`release_milestone`, matching the pattern used by `withdraw_protocol_fees` and the
contract/milestone helpers. Per-escrow token addresses live inside the escrow records,
which are covered by `extend_contract_ttl`, and `Liability(token)` / `AllowedToken(token)`
are bumped on every write.
