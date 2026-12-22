# Protocol Fees

This document describes the escrow protocol-fee model implemented in `contracts/escrow/src/lib.rs`.

## Entrypoints

| Entrypoint | Auth | Behavior |
|---|---|---|
| `set_fee(fee_bps, treasury)` | admin | Sets fee config immediately only when `fee_bps <= current_fee_bps`. Rejects `fee_bps > MAX_FEE_BPS` (`FeeTooHigh`, `49`) and treasury == contract (`InvalidParties`). If `fee_bps > current_fee_bps`, returns `UpgradeNotReady` (`40`) — increases must be timelocked. Emits `("fee_set",) -> (fee_bps, treasury)`. |
| `schedule_fee_change(fee_bps, treasury)` | admin | Schedules a fee/treasury change at `eta = now + PARAM_DELAY_SECS` (`172_800`, 48h). Re-scheduling replaces the pending change and resets the timer. Same validation as `set_fee`. Emits `("fee_sched",) -> (fee_bps, treasury, eta)`. |
| `cancel_fee_change()` | admin | Removes a pending change. `NoPendingUpgrade` (`39`) if none. Emits `("fee_cncl",) -> (fee_bps, treasury)`. |
| `execute_fee_change()` | admin | Applies a pending change after `eta`; before `eta` returns `UpgradeNotReady` (`40`), missing pending returns `NoPendingUpgrade` (`39`). Emits `("fee_exec",) -> (fee_bps, treasury)`. |
| `get_fee_config()` | anyone | Returns `(fee_bps, Option<treasury>)`; default `(0, None)`. |
| `get_pending_fee_change()` | anyone | Returns `PendingFeeChange { fee_bps, treasury, eta }` or `None`. |
| `get_escrow_fee(id)` | anyone | Returns the fee bps snapshotted for escrow `id` (`0` if none). |

## Constants and errors

- `MAX_FEE_BPS = 500` (5%). Values above this fail with `FeeTooHigh` (`49`).
- `PARAM_DELAY_SECS = 172_800` (48h) for timelocked fee increases.
- `UpgradeNotReady` (`40`): direct fee increase attempt, or `execute_fee_change` before `eta`.
- `NoPendingUpgrade` (`39`): cancel/execute with no scheduled fee change.

## Snapshot semantics

`build_escrow` snapshots the current instance `FeeBps` into `DataKey::EscrowFee(id)` when an escrow is created (including `create_and_fund` / stream creation paths that use it). Existing escrows keep their snapshotted rate when config changes; only new escrows use the new rate. `get_escrow_fee(id)` exposes the snapshot.

## Charging model

`fee_for` computes `mul_bps(amount, escrow_fee_bps)` and returns `0` when amount is non-positive, fee is `0`, or no treasury is configured. `pay_out_with_fee` transfers `fee` to the treasury, then transfers `amount - fee` to the freelancer side (team split or payout address). The release event carries the `fee` amount.

Charged (freelancer-side payouts):
- `release_milestone` / `release_milestones` / `release_partial` (milestone releases)
- `claim_milestone` (auto-claim after review window)
- `withdraw_vested` / `stop_stream` freelancer payout (stream)
- `resolve_dispute` / panel `vote_resolution` / `resolve_expired_dispute` via `settle()` (freelancer share only)
- `accept_settlement` and `emergency_withdraw` freelancer portions

Not charged:
- refunds to funders/client (`refund_funders` / `refund_funders_shrink`: cancel, stop_stream client remainder, resign, unfunded expiry/withdraw, settlement client share, dispute client share, emergency-withdraw client portion)
- `pay_bonus` (direct client->freelancer transfer, no fee)
- dispute-bond returns

## Rounding example (`mul_bps`)

`mul_bps(amount, bps) = (amount / 10_000) * bps + ((amount % 10_000) * bps) / 10_000` (floor).

Example: `amount = 33_333`, `fee_bps = 250` (2.5%)
- `q = 33_333 / 10_000 = 3`, `r = 3_333`
- `fee = q * 250 + (r * 250) / 10_000 = 750 + 833_250 / 10_000 = 750 + 83 = 833`
- net to freelancer = `33_333 - 833 = 32_500` (treasury receives `833`)
