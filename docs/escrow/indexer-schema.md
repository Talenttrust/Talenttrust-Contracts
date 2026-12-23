# Escrow indexer schema
| `(1, "chg_prop", id)` | `ChangeOrderProposedEvent { added, added_total }` |
| `(1, "chg_ord", id)` | `ChangeOrderAcceptedEvent { added, added_total }` |
| `(1, "chg_rej", id)` | `ChangeOrderRejectedEvent { id }` |
| `(1, "m_due", id)` | `MilestoneDueEvent { dates }` |
| `(1, "reclaim", id)` | `MilestoneReclaimedEvent { index, refund }` |
| `(1, "payout", id)` | `PayoutAddressEvent { previous, payout }` |
| `(1, "team", id)` | `TeamSplitEvent { payees }` |
| `(1, "seq", id)` | `SequentialEvent { sequential }` |
| `(1, "frozen", id)` | `FrozenEvent { reason }` |
| `(1, "unfrozen", id)` | `UnfrozenEvent { id }` |
| `(1, "compact", id)` | `CompactedEvent { id }` |
| `(1, "migrated")` | `MigratedEvent { migrated }` |
| `(1, "rep_cli", id)` | `ClientRatingEvent { client, rating }` |
| `(1, "rep_void", id)` | `RatingVoidedEvent { freelancer, rating, reason }` |
| `(1, "voted", id)` | `PanelVoteEvent { member, freelancer_bps }` |
| `(1, "vote", id)` | `PanelVoteTallyEvent { voter, freelancer_bps }` |

This page is for indexer authors. It lists every event the escrow contract
publishes, the payload each one carries, and how to backfill state with the
read-only getters.

Source of truth: [`contracts/escrow/src/lib.rs`](../../contracts/escrow/src/lib.rs).
Who may trigger each event, and the preconditions it checks, are in
[events-auth.md](../events-auth.md). Entrypoint signatures are in the
[ABI reference](abi-reference.md).

## Decoding topics

The contract emits two shapes of event:

- **Versioned events** start with `EVENT_SCHEMA_V` (a `u32`, currently `1`),
  then a `Symbol` name, and, for per-escrow events, the escrow id (`u64`):
  `(1, "created", id)`. The payload is a `#[contracttype]` struct, so it
  decodes as an `ScMap` keyed by field name. All of them are published from
  the private `events` module at the bottom of `lib.rs`.
- **Legacy tuple events** start with a `Symbol` name, optionally followed by
  one key (an escrow id, a token address or a `Role`): `("frozen", id)`. The
  payload is a bare value or a tuple, which decodes as an `ScVec` in the order
  shown below.

An indexer can tell the two apart from the first topic: a `u32` means a
versioned event, a `Symbol` means a legacy one. Treat any `u32` other than
`1` as an unknown schema and stop rather than guessing.

All amounts are `i128` in the escrow token's base units. `ContractStatus` is
the status enum after the call's state change.

## Event topics and payloads

One row per `publish` call in `lib.rs` (62 in total: 18 versioned, 44
legacy). Where one call is reached from several entrypoints, every entrypoint
is listed.

### Versioned events (`EVENT_SCHEMA_V = 1`)

| Topic | Payload type and fields | Emitting entrypoint(s) |
|---|---|---|
| `(1, "init")` | `Address`: the new admin | `initialize` |
| `(1, "paused")` | `bool`: `true` when every pause bit was set, `false` when cleared | `set_paused` |
| `(1, "created", id)` | `CreatedEvent { client: Address, freelancer: Address, token: Address, total: i128, milestone_count: u32 }` | `create_contract`, `create_contract_with_review`, `create_and_fund`, `create_contract_sequential`, `create_stream` (all through `build_escrow`) |
| `(1, "deposit", id)` | `DepositEvent { from: Address, amount: i128, funded_amount: i128, status: ContractStatus }` | `deposit_funds`, `deposit_from` (through `apply_deposit`); `create_and_fund` (through `build_escrow`, right after `created`) |
| `(1, "release", id)` | `ReleaseEvent { index: u32, amount: i128, to: Address, released_amount: i128, status: ContractStatus, fee: i128 }` | `claim_milestone`, `release_milestone`, `release_milestones` (once per milestone) |
| `(1, "complete", id)` | `CompletedEvent { released_amount: i128 }` | `claim_milestone`, `release_milestone`, `release_partial`, `release_milestones`, `withdraw_vested` (only when the call releases the last unpaid amount) |
| `(1, "dispute", id)` | `DisputeEvent { by: Address, status: ContractStatus, bond: i128 }` | `open_dispute` |
| `(1, "resolved", id)` | `ResolvedEvent { to_freelancer: i128, to_client: i128, status: ContractStatus, bond_recipient: Option<Address>, bond: i128 }` | `resolve_dispute`, `vote_resolution`, `resolve_expired_dispute` (all through `settle`) |
| `(1, "cancel", id)` | `CancelEvent { refund: i128, to: Address, status: ContractStatus }` | `cancel_contract` |
| `(1, "rep", id)` | `ReputationEvent { freelancer: Address, rating: u32, completed_contracts: u32, total_rating: u32, weight: i128 }` | `issue_reputation` |
| `(1, "submit", id)` | `SubmitEvent { index: u32, submitted_at: u64 }` | `submit_milestone` |
| `(1, "claim", id)` | `ClaimEvent { index: u32, amount: i128 }` | `claim_milestone` (followed by `release`, then `complete` if it was the last milestone) |
| `(1, "rel_part", id)` | `PartialReleaseEvent { index: u32, amount: i128, remaining: i128 }` | `release_partial` (followed by `complete` if it paid the last amount) |
| `(1, "rel_batch", id)` | `BatchReleaseEvent { count: u32, total: i128 }` | `release_milestones` (after one `release` per milestone, before `complete` if all are paid) |
| `(1, "deliver", id)` | `DeliverEvent { index: u32, delivery_hash: BytesN<32> }` | `deliver` |
| `(1, "bonus", id)` | `BonusEvent { amount: i128, cumulative: i128 }` | `pay_bonus` |
| `(1, "terms", id)` | `TermsEvent { terms_hash: BytesN<32> }` | `set_terms` |
| `(1, "evidence", id)` | `EvidenceEvent { submitter: Address, evidence_hash: BytesN<32>, submitted_at: u64 }` | `submit_evidence` |

### Legacy tuple events

| Topic | Payload type and fields | Emitting entrypoint(s) |
|---|---|---|
| `("role_set", role: Role)` | `(account: Address, member: bool)` | `grant_role`, `revoke_role` (through `set_role`) |
| `("adm_prop",)` | `(current_admin: Address, new_admin: Address)` | `propose_admin` |
| `("adm_acc",)` | `(old_admin: Address, new_admin: Address)` | `accept_admin` |
| `("adm_cncl",)` | `Address`: the cancelled pending admin | `cancel_admin_proposal` |
| `("pause",)` | `u32`: the new pause bit flags | `set_pause_flags` |
| `("fee_set",)` | `(fee_bps: u32, treasury: Address)` | `set_fee` |
| `("fee_sched",)` | `(fee_bps: u32, treasury: Address, eta: u64)` | `schedule_fee_change` |
| `("fee_cncl",)` | `(fee_bps: u32, treasury: Address)`: the cancelled change | `cancel_fee_change` |
| `("fee_exec",)` | `(fee_bps: u32, treasury: Address)`: the applied change | `execute_fee_change` |
| `("emerg", id)` | `(to_client: i128, to_freelancer: i128)` | `emergency_withdraw` |
| `("sweep", token: Address)` | `(to: Address, surplus: i128)` | `sweep_surplus` |
| `("payout", id)` | `(old_payee: Address, new_payout: Address)` | `set_payout_address` |
| `("frozen", id)` | `Symbol`: the freeze reason | `freeze_escrow` |
| `("unfrozen", id)` | `()` | `unfreeze_escrow` |
| `("max_open",)` | `u32`: the new per-client open-escrow cap | `set_max_open_escrows` |
| `("tok_allow",)` | `(token: Address, allowed: bool)` | `set_token_allowed` |
| `("allowlist",)` | `bool`: whether the token allowlist is enforced | `set_allowlist_enabled` |
| `("seq", id)` | `bool`: always `true` | `create_contract_sequential` (after `created`) |
| `("team", id)` | `u32`: number of payees | `set_team_split` |
| `("wd_dep", id)` | `(funder: Address, amount: i128, new_funded_amount: i128)` | `withdraw_deposit` |
| `("panel",)` | `(member_count: u32, threshold: u32)` | `set_panel` |
| `("voted", id)` | `(member: Address, freelancer_bps: u32)` | `vote_resolution` |
| `("vote", id)` | `(voter: Address, freelancer_bps: u32)` | `vote_resolution` (once per counted vote, after the panel reaches its threshold and `resolved` is emitted) |
| `("chg_prop", id)` | `(added_milestones: u32, added_total: i128)` | `propose_change_order` |
| `("chg_ord", id)` | `(added_milestones: u32, added_total: i128)` | `accept_change_order` |
| `("chg_rej", id)` | `()` | `reject_change_order` |
| `("m_due", id)` | `Vec<u64>`: per-milestone due timestamps | `set_milestone_due` |
| `("reclaim", id)` | `(index: u32, refund: i128)` | `reclaim_overdue` |
| `("expired", id)` | `i128`: amount refunded | `expire_unfunded` |
| `("settle_p", id)` | `(proposer: Address, freelancer_amount: i128)` | `propose_settlement` |
| `("settled", id)` | `(to_freelancer: i128, to_client: i128)` | `accept_settlement` |
| `("settle_w", id)` | `Address`: the proposer | `withdraw_settlement` |
| `("resign", id)` | `i128`: amount refunded | `resign` |
| `("rep_cli", id)` | `(client: Address, rating: u32)` | `rate_client` |
| `("rep_void", id)` | `(freelancer: Address, rating: u32, reason: Symbol)` | `void_rating` |
| `("migrated",)` | `u32`: entries migrated by the call | `migrate_escrows` |
| `("stream_wd", id)` | `i128`: amount withdrawn | `withdraw_vested` |
| `("stream_st", id)` | `(to_freelancer: i128, to_client: i128)` | `stop_stream` |
| `("amend_p", id)` | `(proposer: Address, nonce: u32)` | `propose_amendment` |
| `("amended", id)` | `(old_total: i128, new_total: i128, refunded: i128)` | `accept_amendment` |
| `("compact", id)` | `u64`: the escrow id | `compact_escrow` |
| `("upg_sched",)` | `(wasm_hash: BytesN<32>, eta: u64)` | `schedule_upgrade` |
| `("upg_cncl",)` | `BytesN<32>`: the cancelled wasm hash | `cancel_upgrade` |
| `("upgraded",)` | `(wasm_hash: BytesN<32>, new_version: u32)` | `execute_upgrade` |

## Polling and backfill

Events are the primary feed, but RPC nodes keep only a limited window of
history, so an indexer that starts late or misses a window has to rebuild
state from the getters below. All of them are read-only and can be simulated
without a signer.

| Getter | Signature | Notes |
|---|---|---|
| `contract_count` | `contract_count() -> u64` | Escrows created so far. Ids are assigned from `1` upward, so `1..=contract_count()` is the full id range. |
| `count_client_escrows` / `count_freelancer_escrows` | `(party: Address) -> u32` | Length of a party's index, for paging. |
| `get_client_escrows` | `get_client_escrows(client: Address, start: u32, limit: u32) -> Vec<u64>` | Ids created by `client`, in creation order. `limit` is clamped to `ESCROW_INDEX_PAGE_SIZE` (50); `start` at or past the end, or `limit == 0`, returns an empty vector. |
| `get_freelancer_escrows` | `get_freelancer_escrows(freelancer: Address, start: u32, limit: u32) -> Vec<u64>` | Same paging rules, for the freelancer side. |
| `get_escrow_summaries` | `get_escrow_summaries(ids: Vec<u64>) -> Result<Vec<EscrowSummary>, EscrowError>` | At most `MAX_SUMMARY_BATCH` (25) ids, else `InvalidAmount`. Unknown and compacted ids are skipped silently, so the result can be shorter than the input. |
| `get_receipt` | `get_receipt(id: u64) -> Option<EscrowReceipt>` | `Some` only for an escrow that was compacted with `compact_escrow`. |

`EscrowSummary` is `{ id, status, total_amount, funded_amount,
released_amount, held, remaining_to_fund, milestones_total,
milestones_released, next_unreleased: Option<u32>, next_release_affordable }`.
`EscrowReceipt` is `{ id, client, freelancer, token, total_amount,
released_amount, refunded_amount, status, milestone_count, closed_at,
reputation_issued }`.

Suggested loop:

1. **Live tail.** Poll contract events from the last stored cursor. Apply
   versioned events by name and legacy events by name; keep the ledger
   sequence and event id as the cursor so a restart resumes without gaps.
2. **Per-party backfill.** For each party you track (or every `client` and
   `freelancer` seen in `(1, "created", id)` payloads), page
   `get_client_escrows` / `get_freelancer_escrows` with `start` stepping by
   50 until a page comes back empty or `start` reaches the matching
   `count_*_escrows`. These indexes only hold escrows created after the index
   shipped; older ids are not backfilled, so fall back to the id range from
   `contract_count` for those.
3. **Snapshot.** Send the collected ids to `get_escrow_summaries` in chunks of
   at most 25 and upsert each `EscrowSummary` by `id`.
4. **Compacted escrows.** Any id you asked for that is missing from the
   summary result is either unknown or compacted. Call `get_receipt(id)`:
   `Some(receipt)` means the escrow reached a terminal state and its storage
   was replaced by the receipt (a `("compact", id)` event marks the moment);
   `None` means the id does not exist. `get_contract` returns
   `EscrowCompacted` for these ids, so do not rely on it during backfill.
5. **Reconcile.** After a backfill, resume the live tail from the newest
   ledger you snapshotted. Summaries are point-in-time, so replaying events
   newer than the snapshot on top of them is safe; replaying older ones is
   not.

## Keeping this page current

Every `publish` call in `lib.rs` must have a row in one of the two tables
above. `indexer_schema_doc_lists_every_publish_topic` in
`contracts/escrow/src/test.rs` fails when a topic is missing, when the row
count no longer matches the number of `publish` calls, or when this page
mentions getters that do not exist.
