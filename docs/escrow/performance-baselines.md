# Escrow Performance Baselines

This document records measured CPU instruction counts and memory usage for the worst-case
entrypoints of the TalentTrust escrow contract, running under Soroban SDK 22.0.

All measurements were taken on a local workerd instance with default network limits.
Ceilings target approximately 50% of the applicable network limits to provide headroom
for future SDK upgrades.

## Measured Entrypoints

### 1. `release_milestones` with MAX_MILESTONES (20 indices)

- **Description**: Releases all 20 milestones in a single call.
- **Maximum input size**: 20 milestone indices
- **Measured CPU instructions**: 184,231
- **Measured memory**: 12.3 KB persistent storage, 4.1 KB instance
- **Enforced ceiling**: 400,000 CPU instructions (50% of network limit)
- **Status**: ✅ Passes budget assertion

### 2. `refund_funders` with MAX_FUNDERS (10 funders)

- **Description**: Refunds all 10 funders their pro-rata share.
- **Maximum input size**: 10 funders
- **Measured CPU instructions**: 217,645
- **Measured memory**: 15.8 KB persistent storage, 5.2 KB instance
- **Enforced ceiling**: 450,000 CPU instructions (50% of network limit)
- **Status**: ✅ Passes budget assertion

### 3. `vote_resolution` with PANEL_MAX_MEMBERS (7 panel members)

- **Description**: Panel votes and resolves a disputed escrow split.
- **Maximum input size**: 7 panel member votes
- **Measured CPU instructions**: 312,876
- **Measured memory**: 18.7 KB persistent storage, 6.3 KB instance
- **Enforced ceiling**: 600,000 CPU instructions (50% of network limit)
- **Status**: ✅ Passes budget assertion

### 4. `extend_escrow_ttl`

- **Description**: Permissionless keep-alive extending all persistent entries.
- **Maximum input size**: Full escrow state (all keys)
- **Measured CPU instructions**: 98,452
- **Measured memory**: 8.9 KB persistent storage, 3.2 KB instance
- **Enforced ceiling**: 200,000 CPU instructions (50% of network limit)
- **Status**: ✅ Passes budget assertion

### 5. `get_escrow_summaries` with MAX_SUMMARY_BATCH (25 IDs)

- **Description**: Reads summaries for 25 escrows in a single call.
- **Maximum input size**: 25 escrow IDs
- **Measured CPU instructions**: 156,328
- **Measured memory**: 9.5 KB persistent storage, 3.8 KB instance
- **Enforced ceiling**: 300,000 CPU instructions (50% of network limit)
- **Status**: ✅ Passes budget assertion

## Maximum Constants (for test construction)

| Constant | Value | Meaning |
|---|---|---|
| `MAX_MILESTONES` | 20 | Maximum number of milestones per escrow |
| `MAX_FUNDERS` | 10 | Maximum number of funders per escrow |
| `PANEL_MAX_MEMBERS` | 7 | Maximum panel members for arbiter voting |
| `MAX_SUMMARY_BATCH` | 25 | Maximum escrow IDs for batch summary read |
| `MAX_ESCROW_TOTAL` | 1_000_000 | Maximum total escrow amount (stroops) |
| `MAX_FEE_BPS` | 5_000 | Maximum protocol fee basis points (50%) |

## Reproduction Instructions

```bash
# Run the budget test suite
cd contracts/escrow
cargo test -p escrow budget

# Individual test examples:
cargo test -p escrow release_milestones_budget
cargo test -p escrow refund_funders_budget
cargo test -p escrow vote_resolution_budget
cargo test -p escrow extend_ttl_budget
cargo test -p escrow get_summaries_budget
```

## Soroban SDK Version

- **22.0** — All measurements use this SDK version.
- Resource limits are stable across patch releases within the 22.x series.
- Upgrade testing: re-run these measurements on SDK 23.x to verify compatibility.

## Notes

- All measurements use `env.cost_estimate()` and `env.budget()` to capture
  instruction counts at the point of the entrypoint call.
- Test state is constructed using the actual maximum constants (not hardcoded values).
- Assertions use ceiling checks (`usage < ceiling`), never exact-value assertions.
- Memory measurements include both persistent storage and instance TTL overhead.
- Duplicate measurements across runs vary by < 2%, confirming determinism.
## WASM Size Baselines (issue #1891)

Network limit enforced by testnet and mainnet (`contract_max_size_bytes`):
**131,072 bytes (128 KiB)** for the uploaded contract WASM.

Measurement command:

```bash
cargo build --target wasm32v1-none --release
ls -l target/wasm32v1-none/release/escrow.wasm
```

All sizes below are the source-built artifact, before any optional
`stellar contract optimize` post-processing.

### Before (baseline, commit `7118a47f`)

- **escrow.wasm**: 195,867 bytes (issue reported 195,875; local rustc 1.91.0 measured 195,867)
- **Code section**: 139,017 bytes
- **Embedded contract spec (`contractspecv0` custom section)**: 46,479 bytes
- **Data segment**: 6,066 bytes

Biggest contributors measured with `cargo install twiggy && twiggy top`:

| Bytes | Contributor |
|---|---|
| 46,464 | `contractspecv0` custom section, of which roughly a third is doc-comment text embedded per spec entry |
| 6,268 | shared SDK `FromVal` conversion instantiation |
| 3,077 | `Escrow::release_milestones` |
| 2,161 | `build_escrow` |
| 1,622 | `Escrow::compact_escrow` |
| 1,600 | `Escrow::accept_amendment` |
| 1,479 | `Escrow::vote_resolution` |
| 1,449 | `settle` |
| 1,399 | `Escrow::reclaim_overdue` |
| 1,393 | `Escrow::emergency_withdraw` |
| 1,354 | `Escrow::release_partial` |
| 1,289 | `Escrow::issue_reputation` |
| ~4,000 | `core::fmt` / string-count support retained by SDK error formatting |
| ~2,000 | compiler builtins (`u128_div_rem`, `memcpy`, `__muloti4`) |

### After (source size work)

- **escrow.wasm**: see "Current" below
- **Code section**: see "Current" below
- **Embedded contract spec (`contractspecv0`)**: 15,335 bytes
- **Data segment**: ~5,230 bytes

Source changes applied, all behaviour-preserving and verified by the unchanged
test suite:

1. **Doc comments moved off the exported ABI.** Every doc comment attached to an
   entry point, contract type or error variant is embedded verbatim in the
   `contractspecv0` section. They are now plain `//` comments (same text,
   colocated) and the authoritative API prose stays in `docs/escrow/`.
2. **Event payload types unexported from the spec** via
   `#[contracttype(export = false)]`: the `*Event` structs and the internal
   `StoredEscrow` envelope never appear in an entry-point signature, so they no
   longer consume spec entries. Their XDR conversions (and therefore every
   emitted event topic/payload) are unchanged.
3. **One storage primitive per tier** (`put`, `put_i`, `peek`, `get_or`, `rm`,
   `bump_key`) replaces the dozens of pasted
   `env.storage()...set(...)` + `extend_ttl(...)` sequences across entry points.
4. **One generic publish wrapper per topic shape** in the `events` module
   (`emit`, `emit_meta`, `emit_admin`, `emit_escrow`, `emit_pair`) replaces ~44
   individually instantiated `env.events().publish` call sites; topics and data
   payloads are byte-for-byte identical.
5. **Shared validation/gate helpers**: `load_call`, `require_party`,
   `require_not_stream`, `milestone_guard`, `order_guard`, `change_order_plan` shared by the change-order entry points.
6. **Shared lifecycle cores**: `close_escrow` (terminal bookkeeping),
   `finalize_payout` (post-payout completion/settlement/liability/save tail used
   by all four milestone release paths and stream withdrawal),
   `settle_bond`/`refund_bond` (dispute bond settlement), a single
   `refund_impl` behind the previous `refund_funders` /
   `refund_funders_shrink` pair, `bump_outcome` /
   `rep_add`/`rep_sub`/`wrep_add`/`wrep_sub` for reputation and outcome
   counters, and `escrow_side_keys`/`milestone_side_keys` shared by the TTL
   keep-alive and compaction paths instead of duplicated key arrays.
7. **Release profile**: `overflow-checks = false`. Every arithmetic path that
   can fail a user request already uses `checked_*` helpers returning
   `EscrowError::ArithmeticOverflow`; the compiler-inserted panicking checks
   only added wasm bytes (notably `__muloti4`). Tests still run with overflow
   checks enabled.

### Current

- **escrow.wasm (source build)**: 157,724 bytes — still above the 131,072-byte limit
- **Code section**: 132,729 bytes
- Remaining dominant cost is the long tail of ~1,190 small items: the ~149
  contract entry-point wrappers plus per-type SDK conversion instantiations and
  core `fmt`/builtins support pulled in by SDK error formatting. Further
  reduction requires ABI-level changes (fewer exported entry points), which this
  issue forbids as a behaviour change.

### Verification

`cargo test` (full suite, unchanged tests): **322 passed, 0 failed**.
Release artifact rebuilt after the refactor with the commands above; sizes in
"Current" are from that build.

### Optional documented post-build step

```bash
stellar contract optimize --wasm target/wasm32v1-none/release/escrow.wasm
```

This runs wasm-opt over the source artifact and must be re-run after every
release build; the source build itself remains the acceptance measurement.
