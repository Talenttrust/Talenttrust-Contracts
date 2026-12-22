# Emergency Exit Rules

## Overview

An escrow that has been paused continuously for `EMERGENCY_EXIT_DELAY_SECS` (30 days) can be wound down by the client or freelancer using `emergency_withdraw`. This returns the escrow to a `Cancelled` state and releases funds according to the last agreed state.

**Important:** The emergency-exit clock is now tracked cumulatively. Short unpauses do **not** reset the clock — only a full cooldown period of being continuously unpaused resets it.

## How the Clock Works

### Accumulated Paused Seconds

The contract tracks `accumulated_paused_secs` — the total number of seconds the escrow has spent paused across all pause cycles. This accumulator is only modified on transitions:

| Transition | Action |
|---|---|
| `unpaused → paused` | Record `PausedAt`; accumulator **unchanged** |
| `paused → unpaused` | Add elapsed time (now - PausedAt) to accumulator; record `UnpausedAt`; if the contract has been fully unpaused for `EMERGENCY_EXIT_DELAY_SECS`, reset accumulator to 0 |

### Emergency Withdraw Availability

`emergency_withdraw` succeeds when:

```
accumulated_paused_secs + current_pause_span >= EMERGENCY_EXIT_DELAY_SECS
```

- `current_pause_span` = 0 if not paused, otherwise `now - PausedAt`
- If the contract has been fully unpaused for the cooldown, the accumulator has been reset to 0, so only the current pause span matters.

### `get_emergency_exit_eta(env) -> Option<u64>`

Returns `Some(eta_secs)` if `eta_secs` more seconds must elapse before the exit clock is satisfied, or `None` if the exit is already available (accumulated + current span >= delay).

### Cooldown Reset

After the contract stays **fully unpaused** for `EMERGENCY_EXIT_DELAY_SECS`, the accumulated pause clock resets to 0. This means a Pauser cannot repeatedly unpause for one ledger every 29 days to block the guaranteed exit forever.

## Security Rationale

The previous design had a vulnerability: a compromised Pauser could unpause for a single ledger, then pause again, which would clear `PausedAt` and restart the 30-day clock. By accumulating paused seconds and only resetting after a full cooldown, the contract makes this attack impossible — the attacker would need to keep the contract unpaused for 30 consecutive days to reset the clock, which defeats the purpose of brief toggles.

## Legacy Keys

The legacy `Paused` and `PausedAt` keys remain readable for existing deployments. They are updated on every pause/unpause transition as before, but no longer solely determine emergency-exit availability — the accumulated accumulator takes precedence.

## Examples

### Scenario 1: Brief unpause + re-pause does NOT reset clock

1. Pause at ledger 100.
2. Unpause at ledger 101 (1 second elapsed → accumulated = 1).
3. Re-pause at ledger 102.
4. The accumulator remains at 1; the exit still requires ~30 more days.

### Scenario 2: Full cooldown unpause DOES reset clock

1. Pause at ledger 100.
2. Unpause at ledger 100 and stay unpaused through ledger 100 + 30 days.
3. The accumulator resets to 0; `emergency_withdraw` is immediately available.

### Scenario 3: Multiple short pauses accumulate

1. Pause at ledger 100 → unpause at 101 (accumulated = 1) → re-pause.
2. Pause again → unpause at 103 (accumulated = 1 + 2 = 3) → re-pause.
3. After many such cycles, accumulated could be significant, but only a full 30-day cooldown unpause resets it.

## Related Changes

- `DataKey::AccumulatedPausedSecs` — tracks total paused seconds across cycles.
- `DataKey::UnpausedAt` — records when the contract most recently became fully unpaused.
- `write_pause_flags` — updated to accumulate elapsed time on unpause and reset after cooldown.
- `emergency_withdraw` — checks accumulated + current span against the delay threshold.
- `get_emergency_exit_eta` — read-only ETA query.
- Test: `emergency_withdraw_repause_resets_clock_short_unpause_keeps_clock` verifies short unpauses don't reset the clock.
- Test: `emergency_withdraw_repause_resets_clock_long_cooldown_resets` verifies long cooldowns do reset it.