# Escrow Contract Reference

Reviewer-facing reference for `contracts/escrow` as implemented in
`contracts/escrow/src/lib.rs`. Related references: [mainnet-readiness.md](mainnet-readiness.md)
(limits, events, risks), [storage-ttl.md](storage-ttl.md) (storage layout and TTL upkeep),
[upgradeable-storage.md](upgradeable-storage.md) (versioned `StoredEscrow` envelope),
[../../DISPUTE_MILESTONE_SCOPE.md](../../DISPUTE_MILESTONE_SCOPE.md) (milestone-scoped disputes)
and [../events-auth.md](../events-auth.md) (event authorization matrix).

Every entrypoint below is reproduced with its real signature from `lib.rs`; mutating
entrypoints take `Env` first and return `Result<T, EscrowError>`, reads return their value
directly. The error enum is capped at 50 Soroban cases (`EscrowError`), and the sync test
`contract_doc_matches_source_entrypoints` fails whenever `lib.rs` grows an entrypoint or an
event emitter that this document does not mention.

## Scope

The live contract holds real token custody and full lifecycle accounting:

- per-escrow state under the versioned `DataKey::ContractV(id)` key (`StoredEscrow::V1`
  envelope; legacy `DataKey::Contract(id)` entries are read transparently and migrated
  lazily on the next write): parties, settlement token, `Milestone { amount, released }`
  vector, `total_amount`, `funded_amount`, `released_amount`, `refunded_amount`, status and
  the reputation-issued flag;
- per-escrow side entries: funding window (`FundBy`), funder contributions (`Funders`),
  payout address (`Payout`), team split (`Team`), sequential flag (`Sequential`), terms and
  per-milestone delivery hashes (`Terms`, `MilestoneSpecs`, `Delivery`), milestone
  submission timestamps and partial payments (`Submitted`, `MilestonePaid`), due dates and
  reclaim flags (`MilestoneDue`, `MilestoneReclaimed`), stream schedule (`Stream`),
  amendments (`Amendment`, `AmendNonce`), change orders (`ChangeOrder`), mutual settlements
  (`Settlement`), escrow-wide dispute state (`DisputeBond`, `DisputeOpenedAt`, `Evidence`,
  `Votes`), milestone-scoped dispute state (`MilestoneDispute`), freeze flag (`Frozen`),
  snapshotted fee (`EscrowFee`), review window (`ReviewWindow`), bonus total (`Bonus`),
  close timestamp (`ClosedAt`) and the post-compaction `Receipt`;
- instance-level state: `Admin`, `NextId`, pause flags and pause start (`PauseFlags`,
  `Paused`, `PausedAt`), fee configuration (`FeeBps`, `Treasury`, `PendingFeeChange`),
  arbiter panel (`Panel`), token allowlist (`AllowlistEnabled`) and per-client open-escrow
  cap (`MaxOpenEscrows`);
- per-address aggregates: freelancer/client `Reputation`, `WeightedRep`,
  `ClientReputation`, `Outcomes`, `BonusTotal`, paginated escrow indexes
  (`ClientEscrows`/`FreelancerEscrows` plus page entries), `RoleMember(Role, Address)`
  role grants, per-token `Liability` counters and the pending two-step admin
  nomination (`PendingAdmin`) plus scheduled WASM upgrade (`PendingUpgrade`, `Version`).

Token movements are real transfers validated by `transfer_checked` (balance-delta checks on
every transfer that touches the contract), tracked against per-token liability counters
(`get_liability`); the solvency invariant (balance >= liability) is asserted in tests and
debug builds. Protocol fees are snapshotted per escrow at creation and paid to the treasury
on freelancer-side payouts.

## Public Entrypoints

### Setup, admin and version

- `initialize(env, admin: Address) -> Result<(), EscrowError>`
- `version(env) -> u32`
- `get_admin(env) -> Result<Address, EscrowError>`
- `propose_admin(env, new_admin: Address) -> Result<(), EscrowError>`
- `accept_admin(env) -> Result<(), EscrowError>`
- `cancel_admin_proposal(env) -> Result<(), EscrowError>`
- `get_pending_admin(env) -> Option<Address>`

### Pause, emergency and solvency

- `set_paused(env, caller: Address, paused: bool) -> Result<(), EscrowError>`
- `set_pause_flags(env, caller: Address, flags: u32) -> Result<(), EscrowError>`
- `get_pause_flags(env) -> u32`
- `get_paused_at(env) -> Option<u64>`
- `is_paused(env) -> bool`
- `emergency_withdraw(env, id: u64, caller: Address) -> Result<(), EscrowError>`
- `get_liability(env, token: Address) -> i128`
- `sweep_surplus(env, token: Address, to: Address) -> Result<i128, EscrowError>`
- `set_payout_address(env, id: u64, payout: Address) -> Result<(), EscrowError>`
- `get_payout_address(env, id: u64) -> Result<Address, EscrowError>`

### Fees and treasury

- `set_fee(env, fee_bps: u32, treasury: Address) -> Result<(), EscrowError>`
- `schedule_fee_change(env, fee_bps: u32, treasury: Address) -> Result<(), EscrowError>`
- `cancel_fee_change(env) -> Result<(), EscrowError>`
- `execute_fee_change(env) -> Result<(), EscrowError>`
- `get_pending_fee_change(env) -> Option<PendingFeeChange>`
- `get_fee_config(env) -> (u32, Option<Address>)`
- `get_escrow_fee(env, id: u64) -> u32`

### Freeze, allowlist and open-escrow caps

- `freeze_escrow(env, id: u64, reason: Symbol) -> Result<(), EscrowError>`
- `unfreeze_escrow(env, id: u64) -> Result<(), EscrowError>`
- `is_frozen(env, id: u64) -> bool`
- `set_token_allowed(env, token: Address, allowed: bool) -> Result<(), EscrowError>`
- `is_token_allowed(env, token: Address) -> bool`
- `set_allowlist_enabled(env, enabled: bool) -> Result<(), EscrowError>`
- `is_allowlist_enabled(env) -> bool`
- `set_max_open_escrows(env, max: u32) -> Result<(), EscrowError>`
- `get_open_escrows(env, client: Address) -> u32`

### Creation and funding

- `create_contract(env, client: Address, freelancer: Address, token: Address, milestone_amounts: Vec<i128>) -> Result<u64, EscrowError>`
- `create_contract_with_review(env, client: Address, freelancer: Address, token: Address, milestone_amounts: Vec<i128>, review_window_secs: u64) -> Result<u64, EscrowError>`
- `create_and_fund(env, client: Address, freelancer: Address, token: Address, milestone_amounts: Vec<i128>) -> Result<u64, EscrowError>`
- `create_contract_sequential(env, client: Address, freelancer: Address, token: Address, milestone_amounts: Vec<i128>) -> Result<u64, EscrowError>`
- `deposit_funds(env, id: u64, amount: i128) -> Result<(), EscrowError>`
- `deposit_from(env, id: u64, funder: Address, amount: i128) -> Result<(), EscrowError>`
- `withdraw_deposit(env, id: u64, funder: Address, amount: i128) -> Result<(), EscrowError>`
- `get_funders(env, id: u64) -> Map<Address, i128>`
- `expire_unfunded(env, id: u64) -> Result<(), EscrowError>`
- `get_fund_by(env, id: u64) -> u64`
- `next_releasable(env, id: u64) -> Result<Option<u32>, EscrowError>`
- `set_team_split(env, id: u64, payees: Vec<(Address, u32)>) -> Result<(), EscrowError>`
- `get_team_split(env, id: u64) -> Vec<(Address, u32)>`

### Milestone lifecycle

- `submit_milestone(env, id: u64, index: u32) -> Result<(), EscrowError>`
- `claim_milestone(env, id: u64, index: u32) -> Result<(), EscrowError>`
- `release_milestone(env, id: u64, index: u32) -> Result<(), EscrowError>`
- `release_partial(env, id: u64, index: u32, amount: i128) -> Result<(), EscrowError>`
- `release_milestones(env, id: u64, indices: Vec<u32>) -> Result<i128, EscrowError>`
- `get_milestone_status(env, id: u64, index: u32) -> Result<MilestoneStatus, EscrowError>`
- `get_submitted_at(env, id: u64, index: u32) -> Option<u64>`
- `get_review_window(env, id: u64) -> Result<u64, EscrowError>`
- `get_milestone_paid(env, id: u64, index: u32) -> Result<i128, EscrowError>`
- `get_milestone(env, id: u64, index: u32) -> Result<Milestone, EscrowError>`
- `pay_bonus(env, id: u64, amount: i128) -> Result<(), EscrowError>`
- `get_bonus(env, id: u64) -> i128`
- `get_bonus_total(env, freelancer: Address) -> i128`

### Due dates and reclaim

- `set_milestone_due(env, id: u64, dates: Vec<u64>) -> Result<(), EscrowError>`
- `get_milestone_due(env, id: u64, index: u32) -> Option<u64>`
- `reclaim_overdue(env, id: u64, index: u32) -> Result<(), EscrowError>`

### Terms and delivery

- `set_terms(env, id: u64, terms_hash: BytesN<32>, milestone_hashes: Vec<BytesN<32>>) -> Result<(), EscrowError>`
- `deliver(env, id: u64, index: u32, delivery_hash: BytesN<32>) -> Result<(), EscrowError>`
- `get_terms(env, id: u64) -> Option<(BytesN<32>, Vec<BytesN<32>>)>`
- `get_delivery(env, id: u64, index: u32) -> Option<BytesN<32>>`

### Escrow-wide disputes

- `open_dispute(env, id: u64, caller: Address) -> Result<(), EscrowError>`
- `resolve_dispute(env, caller: Address, id: u64, freelancer_bps: u32, bond_to_opener: bool) -> Result<(), EscrowError>`
- `resolve_expired_dispute(env, id: u64) -> Result<(), EscrowError>`
- `submit_evidence(env, id: u64, caller: Address, evidence_hash: BytesN<32>) -> Result<(), EscrowError>`
- `get_evidence(env, id: u64) -> Vec<(Address, BytesN<32>, u64)>`
- `get_dispute_bond(env, id: u64) -> Option<(Address, i128)>`
- `set_panel(env, members: Vec<Address>, threshold: u32) -> Result<(), EscrowError>`
- `vote_resolution(env, member: Address, id: u64, freelancer_bps: u32) -> Result<(), EscrowError>`
- `get_panel(env) -> Option<Panel>`
- `get_votes(env, id: u64) -> Map<Address, u32>`

### Milestone-scoped disputes

- `open_milestone_dispute(env, id: u64, index: u32, caller: Address) -> Result<(), EscrowError>`
- `resolve_milestone_dispute(env, caller: Address, id: u64, index: u32, freelancer_bps: u32, bond_to_opener: bool) -> Result<(), EscrowError>`
- `get_milestone_dispute(env, id: u64, index: u32) -> Option<(Address, i128, i128)>`

See [../../DISPUTE_MILESTONE_SCOPE.md](../../DISPUTE_MILESTONE_SCOPE.md) for the lock scope,
bond scaling and accounting invariants.

### Change orders, amendments, settlements and resignation

- `propose_change_order(env, id: u64, amounts: Vec<i128>) -> Result<(), EscrowError>`
- `accept_change_order(env, id: u64) -> Result<(u32, i128), EscrowError>`
- `reject_change_order(env, id: u64) -> Result<(), EscrowError>`
- `get_change_order(env, id: u64) -> Option<Vec<i128>>`
- `propose_amendment(env, id: u64, proposer: Address, new_amounts: Vec<i128>) -> Result<u32, EscrowError>`
- `accept_amendment(env, id: u64, acceptor: Address, nonce: u32) -> Result<(), EscrowError>`
- `get_amendment(env, id: u64) -> Option<Amendment>`
- `propose_settlement(env, id: u64, proposer: Address, freelancer_amount: i128) -> Result<(), EscrowError>`
- `accept_settlement(env, id: u64, acceptor: Address, freelancer_amount: i128) -> Result<(), EscrowError>`
- `withdraw_settlement(env, id: u64, proposer: Address) -> Result<(), EscrowError>`
- `get_settlement(env, id: u64) -> Option<SettlementProposal>`
- `resign(env, id: u64) -> Result<(), EscrowError>`
- `was_resigned(env, id: u64) -> bool`

### Streams

- `create_stream(env, client: Address, freelancer: Address, token: Address, amount: i128, start: u64, end: u64) -> Result<u64, EscrowError>`
- `vested(env, id: u64) -> Result<i128, EscrowError>`
- `get_stream(env, id: u64) -> Result<Stream, EscrowError>`
- `withdraw_vested(env, id: u64) -> Result<i128, EscrowError>`
- `stop_stream(env, id: u64) -> Result<(), EscrowError>`

### Cancellation

- `cancel_contract(env, id: u64) -> Result<(), EscrowError>`

### Reputation and ratings

- `issue_reputation(env, id: u64, rating: u32) -> Result<(), EscrowError>`
- `rate_client(env, id: u64, rating: u32) -> Result<(), EscrowError>`
- `void_rating(env, id: u64, reason: Symbol) -> Result<(), EscrowError>`
- `get_rating(env, id: u64) -> Option<RatingRecord>`
- `get_reputation(env, freelancer: Address) -> Reputation`
- `get_weighted_reputation(env, freelancer: Address) -> WeightedReputation`
- `get_reputation_score(env, freelancer: Address) -> Option<u32>`
- `get_client_reputation(env, client: Address) -> Reputation`
- `get_outcomes(env, addr: Address) -> Outcomes`

### Reads, summaries and storage upkeep

- `get_contract(env, id: u64) -> Result<EscrowContract, EscrowError>`
- `get_escrow_summary(env, id: u64) -> Result<EscrowSummary, EscrowError>`
- `get_escrow_summaries(env, ids: Vec<u64>) -> Result<Vec<EscrowSummary>, EscrowError>`
- `get_receipt(env, id: u64) -> Option<EscrowReceipt>`
- `contract_count(env) -> u64`
- `count_client_escrows(env, client: Address) -> u32`
- `count_freelancer_escrows(env, freelancer: Address) -> u32`
- `get_client_escrows(env, client: Address, start: u32, limit: u32) -> Vec<u64>`
- `get_freelancer_escrows(env, freelancer: Address, start: u32, limit: u32) -> Vec<u64>`
- `extend_escrow_ttl(env, id: u64) -> Result<(), EscrowError>`
- `extend_reputation_ttl(env, freelancer: Address)`
- `compact_escrow(env, id: u64) -> Result<(), EscrowError>`
- `migrate_escrows(env, ids: Vec<u64>) -> Result<u32, EscrowError>`

### Roles and upgrades

- `grant_role(env, role: Role, account: Address) -> Result<(), EscrowError>`
- `revoke_role(env, role: Role, account: Address) -> Result<(), EscrowError>`
- `has_role(env, role: Role, account: Address) -> bool`
- `schedule_upgrade(env, wasm_hash: BytesN<32>) -> Result<(), EscrowError>`
- `cancel_upgrade(env) -> Result<(), EscrowError>`
- `execute_upgrade(env) -> Result<(), EscrowError>`
- `get_pending_upgrade(env) -> Option<PendingUpgrade>`

## Function Semantics

### `initialize(env, admin: Address) -> Result<(), EscrowError>`

One-time setup of the operational admin; fails with `AlreadyInitialized` on a second call
and seeds `NextId`, the pause flags and the instance TTL.

### Creation and funding

`create_contract` and its variants authenticate the client, validate parties (the client,
freelancer and token must be distinct and must not be the contract or the admin), milestone
count (`1..=MAX_MILESTONES`), per-milestone minimums and the checked total against
`MAX_ESCROW_TOTAL`, snapshot the protocol fee, open a funding window and append the escrow
to both party indexes; they return the new `u64` id. `create_and_fund` also transfers the
full total from the client and stores the escrow already `Funded`; `create_contract_sequential`
marks the escrow so milestones may only be released in order; `create_contract_with_review`
stores a non-default review window. `deposit_funds` / `deposit_from` move real tokens into
the contract (client or sponsor funded, contributions tracked per funder up to
`MAX_FUNDERS`), reject overfunding and expired funding windows, and flip `Created` to
`Funded` once the total is reached. `withdraw_deposit` lets a funder pull part of their own
contribution back while the escrow is still `Created`. `expire_unfunded` cancels an escrow
whose funding window elapsed with nothing released, refunding any partial deposit.

### Milestone lifecycle

`submit_milestone` (freelancer) records the submission timestamp after checking that held
funds still cover the milestone; the review window then runs. `release_milestone` (client)
and `release_milestones` (client, all-or-nothing batch) pay the unpaid remainder of the
milestone(s) through `pay_out` (protocol fee to the treasury, remainder to the payout
address or team split) and mark the milestone(s) released; sequential escrows enforce order.
`release_partial` (client) pays any portion, tracking the paid amount per milestone until
it reaches the milestone amount. `claim_milestone` (freelancer) pays a submitted milestone
once its review window elapsed. Every path validates the milestone index, rejects double
release (`MilestoneAlreadyReleased`), reclaimed milestones and insufficient held funds, and
runs the completion check. `pay_bonus` moves a tip directly from client to freelancer
without touching held funds.

### Disputes

`open_dispute` (either party) requires held funds, collects a refundable bond of
`dispute_bond(total_amount)` from the opener, records the opening timestamp and moves the
whole escrow to `Disputed`, freezing every release path. `resolve_dispute` is restricted to
a caller holding the `Resolver` role (the admin holds it implicitly) who is not a party; it
splits the held balance by `freelancer_bps` through `pay_out` plus funder refunds, settles
the bond to the opener or counterparty and records win/loss outcomes. Escrows at or above
`PANEL_THRESHOLD_AMOUNT` must instead be settled by `vote_resolution` from the configured
arbiter panel (`set_panel`), which settles once `threshold` members converge on one split.
`resolve_expired_dispute` lets anyone settle a dispute unresolved for `DISPUTE_TIMEOUT_SECS`
at the fixed timeout split. `submit_evidence` records up to `MAX_EVIDENCE_PER_PARTY`
evidence hashes per party. `open_milestone_dispute` locks a single contested milestone
(bond scaled to that milestone's remaining amount, escrow stays `Funded`) and
`resolve_milestone_dispute` settles only that milestone's remaining amount and bond; see the
milestone-scope reference linked above.

### Change orders, amendments and settlements

`propose_change_order` / `accept_change_order` append extra milestones (mutually accepted),
`reject_change_order` drops the proposal. `propose_amendment` / `accept_amendment` replace
milestone amounts with a two-party nonce. `propose_settlement` / `accept_settlement` close
an escrow by mutual consent, splitting the held balance exactly as proposed;
`withdraw_settlement` cancels a pending proposal.

### Cancellation, reclaim and emergency exit

`cancel_contract` (client) refunds everything held except amounts backing submitted
milestones or open milestone-scoped disputes, which stay claimable or resolvable.
`reclaim_overdue` (client) refunds a milestone whose agreed due date passed without any
submission. `emergency_withdraw` (either party) is the guaranteed exit once a continuous
pause lasted `EMERGENCY_EXIT_DELAY_SECS`: it splits the held balance (submitted and disputed
milestones count towards the freelancer side), returns any escrow-wide bond and closes the
escrow as `Cancelled`.

### Reputation

`issue_reputation` (client, 1..=5, once per completed or resolved escrow) and `rate_client`
(freelancer) update reputation aggregates; `void_rating` reverses an issued rating for a
documented reason. Value-weighted aggregates and dispute win/loss outcome counters are
exposed by the reputation reads above.

### Storage upkeep and upgrades

`extend_escrow_ttl` / `extend_reputation_ttl` are permissionless keep-alives for the escrow
entry, its side entries and per-address aggregates. `compact_escrow` replaces a terminal
escrow with an immutable `EscrowReceipt` once rating eligibility is settled.
`migrate_escrows` eagerly migrates legacy entries into the `StoredEscrow::V1` envelope.
`schedule_upgrade` / `execute_upgrade` manage the time-locked WASM upgrade; `grant_role` /
`revoke_role` delegate the `Pauser` and `Resolver` roles.

## Lifecycle Model

Statuses: `Created`, `Funded`, `Completed`, `Disputed`, `Resolved`, `Cancelled` (the
`ContractStatus` enum has no other variants).

Edges guarded by the `transition` function in `lib.rs`:

| From | To | Trigger |
|---|---|---|
| `Created` | `Funded` | a deposit reaches the milestone total, or `create_and_fund` |
| `Created` | `Completed` | the last milestone is released while still unfunded |
| `Funded` | `Completed` | the last milestone is released (`release_milestone`, `release_partial`, `release_milestones`, `claim_milestone`, `withdraw_vested`) |
| `Created` | `Disputed` | `open_dispute` on an unfunded escrow with held funds |
| `Funded` | `Disputed` | `open_dispute` |
| `Disputed` | `Resolved` | `resolve_dispute`, a `vote_resolution` threshold, `resolve_expired_dispute` or `accept_settlement` on a disputed escrow |
| `Created` | `Cancelled` | `cancel_contract`, `expire_unfunded`, or `reclaim_overdue` closing the last outstanding milestone |
| `Funded` | `Cancelled` | `cancel_contract`, `reclaim_overdue` closing the remainder, or `stop_stream` |

Dedicated edges implemented outside the `transition` table, each guarded by its own status
checks:

- `accept_change_order`: `Created` / `Funded` / `Completed` -> `Created` reopen (the
  reopen of a `Completed` escrow re-checks the per-client open-escrow slot, clears
  `ClosedAt` and opens a fresh funding window).
- `accept_amendment`: `Funded` -> `Created` reopen when the funded balance no longer
  covers the amended total, `Created` -> `Funded` when it does, and a completion check that
  may end in `Completed`.
- `accept_settlement`: `Created` / `Funded` / `Disputed` -> `Resolved` by mutual consent,
  also returning any escrow-wide dispute bond.
- `emergency_withdraw`: `Created` / `Funded` / `Disputed` -> `Cancelled` direct assignment
  after the emergency-pause delay.

Milestone-scoped disputes deliberately change no status: the escrow stays `Funded` (or
`Cancelled` if the client cancelled around the contested milestone) until every milestone is
settled and the completion check runs.

## Events

Structured events carry `EVENT_SCHEMA_V` (`1`) as the first topic plus a short topic and,
where applicable, the escrow id, with a versioned payload struct:

| Topic | Emitter | Payload |
|---|---|---|
| `init` | `events::init` | admin address |
| `paused` | `events::paused` | new boolean state |
| `created` | `events::created` | `CreatedEvent` |
| `deposit` | `events::deposit` | `DepositEvent` |
| `release` | `events::release` | `ReleaseEvent` |
| `complete` | `events::completed` | `CompletedEvent` |
| `dispute` | `events::dispute` | `DisputeEvent` |
| `resolved` | `events::resolved` | `ResolvedEvent` |
| `mdisp` | `events::milestone_dispute` | `MilestoneDisputeEvent` |
| `mres` | `events::milestone_resolved` | `MilestoneResolvedEvent` |
| `cancel` | `events::cancel` | `CancelEvent` |
| `rep` | `events::reputation` | `ReputationEvent` |
| `submit` | `events::submit` | `SubmitEvent` |
| `claim` | `events::claim` | `ClaimEvent` |
| `rel_part` | `events::partial_release` | `PartialReleaseEvent` |
| `rel_batch` | `events::batch_release` | `BatchReleaseEvent` |
| `deliver` | `events::deliver` | `DeliverEvent` |
| `bonus` | `events::bonus` | `BonusEvent` |
| `terms` | `events::terms` | `TermsEvent` |
| `evidence` | `events::evidence` | `EvidenceEvent` |

Operational and legacy topics are emitted with their short symbol only:
`adm_prop`, `adm_acc`, `adm_cncl`, `role_set`, `pause`, `fee_set`, `fee_sched`, `fee_cncl`,
`fee_exec`, `upg_sched`, `upg_cncl`, `upgraded`, `migrated`, `panel`, `vote`, `voted`,
`seq`, `team`, `payout`, `frozen`, `unfrozen`, `allowlist`, `tok_allow`, `max_open`,
`sweep`, `wd_dep`, `reclaim`, `m_due`, `amend_p`, `amended`, `chg_prop`, `chg_ord`,
`chg_rej`, `settle_p`, `settle_w`, `settled`, `resign`, `rep_cli`, `rep_void`, `stream_wd`,
`stream_st`, `emerg`, `expired`, `compact`.

## Not implemented

This reference previously documented creation, finalization, migration, dispute-simulation,
emergency-pause and readiness entry points that do not exist in `lib.rs`; they have been
removed from this document. Terminal escrows are closed by the lifecycle itself and
compacted into an immutable `EscrowReceipt` by `compact_escrow`, payout routing is handled
by `set_payout_address`, pausing is the bitmask API `set_pause_flags` / `get_pause_flags`
with `emergency_withdraw` as the guaranteed exit, and creation takes no funding-mode flag.
There is no partially funded status: partial funding is the `Created` status with
`funded_amount < total_amount`.
