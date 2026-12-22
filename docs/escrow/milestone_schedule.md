# Escrow Milestone Due Dates

Per-milestone due dates are agreed by the client before funding and let the
client reclaim a milestone the freelancer never submitted. The implementation
lives in `contracts/escrow/src/lib.rs`.

`Milestone { amount, released }` is a stored `contracttype`, so its layout is
unchanged. Due dates and reclaim flags live in side entries, exactly like
`DataKey::MilestoneSpecs` / `DataKey::Delivery`:

| Key | Value | Purpose |
|---|---|---|
| `DataKey::MilestoneDue(id)` | `Vec<u64>` | Ledger timestamps, index-aligned with the escrow's milestones |
| `DataKey::MilestoneDueAck(id)` | `bool` | Set once the freelancer acknowledged the current schedule |
| `DataKey::MilestoneReclaimed(id, index)` | `bool` | Set once the client reclaimed that milestone |
| `DataKey::ChangeOrderDue(id)` | `Vec<u64>` | Proposed dates for a pending change order's appended milestones |
| `DataKey::MilestoneDispute(id, index)` | `(Address, i128, i128)` | Open milestone-scoped dispute `(opener, remaining, bond)`; see `docs/DISPUTE_MILESTONE_SCOPE.md` |

The side entries are created lazily; an escrow without a `MilestoneDue` entry
has no deadlines and can never have a milestone reclaimed.

## API

### `set_milestone_due(env, id, dates: Vec<u64>)`

The client commits optional deadlines for the escrow's milestones.

- Only while the escrow is `Created` with nothing deposited (same window as
  `set_terms`); afterwards `InvalidStatus`.
- `dates` is either empty (clears any deadlines) or exactly one entry per
  milestone; any other length fails with `InvalidMetadata`.
- Dates must be strictly increasing (`d[i + 1] > d[i]`) and strictly in the
  future (`due > env.ledger().timestamp()`), else `InvalidMetadata`.
- Changing (or clearing) the schedule clears any prior freelancer
  acknowledgement.
- Gated by the `PAUSE_CREATE` pause category and `require_not_frozen`.
- Emits `("m_due", id) -> dates`.

### `accept_milestone_due(env, id)`

The freelancer acknowledges the escrow's current due date schedule, making it
enforceable through `reclaim_overdue`.

- Requires a non-empty configured schedule (`InvalidMetadata` otherwise).
- Gated by the `PAUSE_CREATE` pause category and `require_not_frozen`.
- Cleared whenever `set_milestone_due` changes the schedule.
- Emits `("m_ack", id) -> ()`.

### `get_milestone_due(env, id, index) -> Option<u64>` / `is_milestone_due_acked(env, id) -> bool`

The deadline agreed for a milestone, or `None` when the escrow has no schedule
or the index is out of range; and whether the freelancer acknowledged the
current schedule.

### `reclaim_overdue(env, id, index)`

The client refunds a milestone whose deadline has passed without a submission.

- Requires `now > due` (`NotExpired` when the deadline has not passed) and a
  configured deadline (`InvalidMetadata` when the milestone has none).
- Requires the freelancer to have acknowledged the current schedule
  (`InvalidStatus` until `accept_milestone_due` is called, or after a schedule
  change).
- Rejected while the milestone is submitted (`InvalidStatus`), already released
  or already reclaimed (`MilestoneAlreadyReleased`), and once the escrow is no
  longer `Created` / `Funded` (`InvalidStatus`).
- The reclaimed milestone absorbs the escrow's unfunded share first, so only its
  funded unpaid value is refunded:
  `refund = max(0, unpaid - (total_amount - funded_amount))`, capped at the
  funds actually held. On a partially funded escrow a milestone that was never
  covered therefore refunds nothing. The refund is distributed pro-rata to the
  escrow's funders (the client when there is no funder record), and funder
  contributions are reduced with it so later refunds stay proportional.
- `total_amount` shrinks by the milestone's unpaid amount and `funded_amount` by
  the refund; liability is reduced by the refund, and an optional outstanding
  settlement proposal is cleared. If the escrow is `Created` and the shrunk
  total equals `funded_amount`, it transitions to `Funded`. A partially paid
  milestone keeps its earlier payment; it can no longer be submitted, delivered
  or released.
- When no milestone is left outstanding the remainder is closed as `Cancelled`
  (any held funds are refunded first) and `ClosedAt` is recorded.
- Gated by the `PAUSE_CANCEL` pause category and `require_not_frozen`; stream
  escrows are rejected (`InvalidStatus`) because they settle only through
  `withdraw_vested` / `stop_stream`.
- Emits `("reclaim", id) -> (index, refund, status)`.
- `extend_escrow_ttl` keeps all due date side entries alive.

## Accounting

The core invariants are unchanged:

```text
0 <= released_amount <= funded_amount <= total_amount
```

Reclaiming milestone `i` refunds
`min(max(0, unpaid_i - (total_amount - funded_amount)), funded_amount - released_amount)`
and subtracts `unpaid_i` from `total_amount` and the refunded part from
`funded_amount`, leaving the remainder-to-fund consistent. The unfunded share is
consumed first, so reclaiming a never-funded milestone on a partially funded
escrow refunds nothing; when the shrunk total equals `funded_amount` a `Created`
escrow becomes `Funded`. When every milestone is released or reclaimed,
`funded_amount == released_amount` holds for the terminal `Cancelled` state.

## Example

```text
create_contract(client, freelancer, token, [100, 200])
set_milestone_due(id, [t0 + 7d, t0 + 14d])   // before any deposit
accept_milestone_due(id)                     // freelancer consent

deposit_funds(id, 300)
// t0 + 7d + 1, milestone 0 still unsubmitted
reclaim_overdue(id, 0)
// -> 100 refunded to the funders
// -> total_amount = 200, funded_amount = 200
```

## Test coverage

`contracts/escrow/src/test.rs` covers setup before/after deposit, past-date,
length and monotonicity validation, client-only authorization, freelancer
acknowledgement and its reset on schedule changes, the not-yet-due and
submitted rejections, partial payments, pro-rata sponsor refunds on partially
and fully funded escrows, the `Created` -> `Funded` transition when the shrunk
total is fully covered, pause / freeze / stream gating and TTL extension.

### `propose_change_order_with_due(env, id, amounts, due_dates)`

Like `propose_change_order`, carrying deadlines for appended milestones.
Escrows with a schedule need exactly one strictly increasing date per appended
milestone, later than the last existing date; escrows without a schedule need
empty `due_dates`; otherwise `InvalidMetadata`. Acceptance appends the dates
to `MilestoneDue`; rejection, acceptance and compaction remove
`ChangeOrderDue`, and `extend_escrow_ttl` keeps it alive.
