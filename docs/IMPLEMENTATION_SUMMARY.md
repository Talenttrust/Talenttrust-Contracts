# Time Management Summary

## Overview

The escrow contract (`contracts/escrow/src/lib.rs`) reads wall-clock ledger time directly via `env.ledger().timestamp()`. There is no separate time wrapper module.

Because `env.ledger().timestamp()` comes from Stellar validator consensus, callers cannot manipulate timestamps, and all time-based transitions are deterministic on-chain and in unit tests.

## Time-Based Constants

All time-window constants are defined in `contracts/escrow/src/lib.rs`:

- **`FUNDING_WINDOW_SECS`** (`14 * 86_400`, 14 days): Funding window after creation. After `created_at + FUNDING_WINDOW_SECS`, an escrow still in `Created` cannot be funded and may be expired.
- **`DISPUTE_TIMEOUT_SECS`** (`2_592_000`, 30 days): Timeout for unresolved `Disputed` escrows before anyone can settle via `resolve_expired_dispute`.
- **`SETTLEMENT_VALID_SECS`** (`7 * 86_400`, 7 days): Validity window for mutual settlement proposals. After `created_at + SETTLEMENT_VALID_SECS`, `accept_settlement` returns `SettlementMismatch`.
- **Review-window bounds**:
  - `MIN_REVIEW_WINDOW_SECS` (`3_600`, 1 hour)
  - `DEFAULT_REVIEW_WINDOW_SECS` (`7 * 86_400`, 7 days)
  - `MAX_REVIEW_WINDOW_SECS` (`30 * 86_400`, 30 days)
- **Governance & emergency delays**:
  - `UPGRADE_DELAY_SECS` (`172_800`, 48 hours)
  - `PARAM_DELAY_SECS` (`172_800`, 48 hours)
  - `EMERGENCY_EXIT_DELAY_SECS` (`30 * 86_400`, 30 days)

## Testing

Tests in `contracts/escrow/src/test.rs` set and advance timestamps deterministically using `env.ledger().with_mut(|li| li.timestamp = ...)` or `env.ledger().set(...)`.

```bash
cargo test
```
