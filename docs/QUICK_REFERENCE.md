# Time Management Quick Reference

## Ledger Timestamp Access

The escrow contract reads the current ledger timestamp directly from the Soroban environment:

```rust
let now: u64 = env.ledger().timestamp();
```

Timestamps are Unix timestamps in seconds provided by Stellar network validators.

## Time-Based Constants (`contracts/escrow/src/lib.rs`)

| Constant | Value | Description |
| --- | --- | --- |
| `FUNDING_WINDOW_SECS` | `14 * 86_400` (14 days) | Funding window after escrow creation; afterwards an unfunded escrow in `Created` can no longer be funded and may be expired by anyone. |
| `DISPUTE_TIMEOUT_SECS` | `2_592_000` (30 days) | Maximum time a `Disputed` escrow may stay unresolved before anyone can settle it via `resolve_expired_dispute`. |
| `SETTLEMENT_VALID_SECS` | `7 * 86_400` (7 days) | Validity window for a mutual settlement proposal; after `created_at + SETTLEMENT_VALID_SECS`, `accept_settlement` returns `SettlementMismatch`. |
| `MIN_REVIEW_WINDOW_SECS` | `3_600` (1 hour) | Minimum allowed review window after a milestone submission. |
| `DEFAULT_REVIEW_WINDOW_SECS` | `7 * 86_400` (7 days) | Default review window used by `create_contract`, `create_contract_sequential`, and `create_and_fund`. |
| `MAX_REVIEW_WINDOW_SECS` | `30 * 86_400` (30 days) | Maximum allowed review window after a milestone submission. |

Additional time-lock constants in `contracts/escrow/src/lib.rs`:

- `UPGRADE_DELAY_SECS`: `172_800` (48 hours) — delay before executing a scheduled WASM upgrade.
- `PARAM_DELAY_SECS`: `172_800` (48 hours) — delay before executing a scheduled governance parameter change.
- `EMERGENCY_EXIT_DELAY_SECS`: `30 * 86_400` (30 days) — minimum continuous pause before either party can force an emergency exit.

## Testing with Ledger Time

In unit tests (`contracts/escrow/src/test.rs`), control ledger time explicitly via `soroban_sdk::testutils::Ledger`:

```rust
use soroban_sdk::testutils::Ledger;

env.ledger().with_mut(|li| {
    li.timestamp = 1_000_000;
});

// Advance time by a constant duration
env.ledger().with_mut(|li| {
    li.timestamp += DEFAULT_REVIEW_WINDOW_SECS;
});
```

## Verification Checklist

- [ ] Use `env.ledger().timestamp()` directly for on-chain time checks
- [ ] Use checked arithmetic (`checked_add`, etc.) when computing deadlines
- [ ] Set and advance ledger timestamps explicitly in tests
