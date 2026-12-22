# Milestone-Scoped Dispute Scope

Dispute state is scoped to one milestone. A disputed milestone pauses only its own release
path; undisputed milestones remain eligible to flow through the escrow lifecycle.

## Overview

When a party opens a dispute using `open_milestone_dispute(id, index, caller)`, only the
specific milestone at the given index is locked. The rest of the escrow continues to operate
normally. This isolation prevents a single contested deliverable from blocking every other
milestone release, claim or partial release — the failure mode of the escrow-wide
`open_dispute` path, which moves the whole escrow to `Disputed`.

## Storage

The dispute state is stored under the side-entry data key `DataKey::MilestoneDispute(id, index)`,
which records a tuple of:

- **opener**: The address that opened the dispute (client or freelancer)
- **remaining**: The remaining unpaid amount of the disputed milestone at dispute open time
- **bond**: The dispute bond posted by the opener, scaled to the milestone's remaining amount

The escrow itself keeps its current `ContractStatus` (`Funded` while the milestone dispute is
open) — only the individual milestone is locked. The key is covered by `extend_escrow_ttl`
(per-index side entry), removed by `compact_escrow`, and pinned by the exhaustive
`DataKey` match plus the golden XDR vector test.

## Entrypoints

### `open_milestone_dispute(env, id, index, caller)`

- **Authenticates** `caller`, who must be the escrow's client or freelancer (`Unauthorized`
  otherwise).
- **Validates** that the escrow exists, is not frozen, is `Funded`, and that the milestone is
  unreleased and unreclaimed (`MilestoneAlreadyReleased` otherwise).
- **Rejects** a second dispute on the same milestone; the error enum is at the Soroban
  50-case cap, so the duplicate-entry code `DuplicateIndex` is reused.
- **Collects** a dispute bond scaled to the milestone's remaining amount:
  `bond = dispute_bond(remaining)` (2% of the remaining amount, floor `0`). The bond is
  transferred from the opener and added to the token liability (`get_liability` = held
  funds + bonds).
- **Records** the dispute state using `DataKey::MilestoneDispute(id, index)` and increments
  the opener's `Outcomes::disputes_opened` counter.
- **Preserves** the escrow-wide `Funded` status — other milestones can still be released.
- **Emits** `(1, "mdisp", id) -> MilestoneDisputeEvent { index, opener, remaining, bond }`.

### `resolve_milestone_dispute(env, caller, id, index, freelancer_bps, bond_to_opener)`

- **Restricts** resolution to a caller holding the `Resolver` role (the admin holds it
  implicitly) who is not a party to the escrow, exactly like `resolve_dispute`
  (`Unauthorized` otherwise).
- **Splits** only the disputed milestone's remaining amount according to `freelancer_bps`
  (`InvalidSplit` above 10,000 bps):
  - `to_freelancer = mul_bps(remaining, freelancer_bps)`, paid through `pay_out`
  - `to_client = remaining - to_freelancer`, refunded with `refund_funders_shrink`
- **Marks** the disputed milestone settled (`released = true`) and clears its partial-paid
  and submitted side entries; other milestones are untouched.
- **Settles** the bond: it returns to the opener when `bond_to_opener` is true, otherwise to
  the counterparty. Bond settlement is never part of the held balance.
- **Updates** milestone outcomes for both parties through the shared win/loss threshold
  (`freelancer_bps >= DISPUTE_WIN_THRESHOLD_BPS`).
- **Runs** the completion check: the escrow transitions to `Completed` (and emits
  `(1, "complete", id)`) only when every milestone is settled.
- **Emits** `(1, "mres", id) -> MilestoneResolvedEvent { index, freelancer_bps,
  to_freelancer, to_client, bond, bond_recipient }`.

## Independent Milestone Operation

| Scenario | Behavior |
|---|---|
| Release milestone M while milestone N is disputed | Allowed when M is otherwise eligible (in-order for sequential escrows) |
| `release_milestone` on the disputed milestone | Rejected with `InvalidStatus` (error-code reuse; the enum is capped at 50 cases) |
| `release_partial` on the disputed milestone | Rejected with `InvalidStatus` |
| `release_milestones` batch containing the disputed index | Rejected with `InvalidStatus` (all-or-nothing validation) |
| `claim_milestone` on the disputed milestone | Rejected with `InvalidStatus` |
| `reclaim_overdue` on the disputed milestone | Rejected with `InvalidStatus` |
| `cancel_contract` while a milestone dispute is open | Refunds only undisputed, unsubmitted milestones; the disputed milestone's remaining amount and its bond stay held |
| Other eligible milestones continue to operate | Unrelated milestones flow normally |
| Completing the final undisputed milestone | Correctly marks the escrow `Completed` once no disputed milestone is left |
| Resolving the final outstanding dispute | Correctly updates escrow completion state |
| Emergency exit (`emergency_withdraw`) | Treats a disputed milestone like a submitted one: its remaining amount stays on the freelancer side of the split and the dispute record is cleared |

Resolution stays available on a `Cancelled` escrow, so a cancel can never strand the locked
milestone amount: the resolver still splits it and settles the bond.

## Accounting Invariants

- **Funded amount**: unchanged by opening a milestone dispute; reduced only by the refunded
  half of the split at resolution.
- **Released amount**: increased by the freelancer-side share of the disputed milestone only.
- **Liability**: after opening, `get_liability(token) == held funds + posted bonds`; after
  resolution the milestone split and the bond both leave the liability ledger, so liability
  again equals held funds (zero once every milestone is settled).
- **Bonds**: settled independently of the held balance and never counted as escrow funds.
- **Escrow status**: stays `Funded` during a milestone dispute and reaches `Completed` once
  everything is settled.

## Regression Tests

Tests are named `milestone_dispute_*` in `contracts/escrow/src/test.rs` and run with
`cargo test -p escrow milestone_dispute`:

1. `milestone_dispute_locks_only_that_milestone` — single milestone dispute: every mutation
   path on the disputed index is rejected, other milestones still release, the split and bond
   settle only that milestone, liability equals held funds plus bonds, and the escrow
   completes afterwards.
2. `milestone_dispute_bond_returned_to_opener` — bond settlement to the opener and full
   completion.
3. `milestone_dispute_double_open_rejected` — double-open prevention plus independent
   disputes on different milestones.
4. `milestone_dispute_requires_a_party` — opening auth (non-party `Unauthorized`, released
   milestone rejected).
5. `milestone_dispute_resolver_auth` — a party acting as resolver, a non-resolver, resolving
   a milestone without an open dispute, and an invalid split.
6. `milestone_dispute_pause_and_freeze_gates` — the dispute and release pause categories and
   the freeze gate; resolution stays available so funds are never stranded.
7. `milestone_dispute_cancel_keeps_locked_amount` — cancellation keeps the disputed
   milestone's remaining amount (and bond) held, and the resolver settles it afterwards.
8. `milestone_dispute_outcomes_recorded` — win/loss outcome accounting for both parties.
