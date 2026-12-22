# TalentTrust Contracts

## Live

- Website: https://talenttrust-frontend.vercel.app
- Docs: https://talenttrust-frontend.vercel.app/docs
- API: https://talenttrust-backend.vercel.app (docs at [/docs](https://talenttrust-backend.vercel.app/docs))
- Contract (testnet): [`CCZMIVUBMG5SBC47SDTC32RWLBJ2HW2DCFVWJEOKCH2IFJBZGBKTXK5W`](https://stellar.expert/explorer/testnet/contract/CCZMIVUBMG5SBC47SDTC32RWLBJ2HW2DCFVWJEOKCH2IFJBZGBKTXK5W)

Soroban smart contract for the TalentTrust freelancer escrow protocol on Stellar.
Clients lock payment for a job into escrow, release it milestone by milestone as
work is approved, and either party can raise a dispute that the protocol admin settles.
Clients can also pay a tip or bonus that is transferred directly to the freelancer and
recorded for reputation and analytics.

## Deployments

| Network | Contract | ID | Explorer |
| --- | --- | --- | --- |
| Stellar testnet | escrow | `CCZMIVUBMG5SBC47SDTC32RWLBJ2HW2DCFVWJEOKCH2IFJBZGBKTXK5W` | [stellar.expert](https://stellar.expert/explorer/testnet/contract/CCZMIVUBMG5SBC47SDTC32RWLBJ2HW2DCFVWJEOKCH2IFJBZGBKTXK5W) |

The contract is initialized with admin `GA7TXEBMEPQCLHIYCWDN7RKAO5IMRD2UV7O7TZXMEW6VZUMEXNR4XBB5`.
Machine-readable details are in [deployments/testnet.json](deployments/testnet.json).

## Contract interface (`contracts/escrow`)

| Function | Auth | Description |
| --- | --- | --- |
| `initialize(admin)` | admin | One-time setup |
| `create_contract(client, freelancer, token, milestone_amounts) -> u64` | client | Create an escrow with up to 20 milestones. Rejects self-referential parties (client, freelancer or token equal to the contract address), the admin as client or freelancer, milestones below `MIN_MILESTONE_AMOUNT` (1 000 000), and totals above `MAX_ESCROW_TOTAL` (10¹⁸). Validation order: parties → milestones → amounts. |
| `create_and_fund(client, freelancer, token, milestone_amounts) -> u64` | client + freelancer | Validate, create, accept and fully fund an escrow atomically (both signatures, one escrow write; same validation as `create_contract`); emits `created`, `accepted`, then `deposit` |
| `accept_escrow(id)` / `is_accepted(id)` | freelancer / - | The named freelancer accepts while `Created`; repeating acceptance is a no-op. New escrows require acceptance before funding; legacy escrows without the marker retain prior behavior |
| `create_contract_sequential(client, freelancer, token, milestone_amounts) -> u64` | client | Same as `create_contract`, but milestones must be released strictly in order (`OutOfOrder` (`28`) otherwise); emits `("seq", id) -> true` |
| `create_stream(client, freelancer, token, amount, start, end) -> u64` | client | One-milestone escrow vesting linearly from `start` to `end` (`end - start >= 1 hour`, else `InvalidSchedule` (`50`)); funded with `deposit_funds`; milestone releases and `cancel_contract` return `InvalidStatus` |
| `create_stream_with_cliff(client, freelancer, token, amount, start, cliff, end) -> u64` | client | Stream with no vesting before `cliff` (`start <= cliff < end`); from the cliff onward, vesting follows the linear `start..end` schedule. The usual minimum stream duration applies; invalid schedules return `InvalidSchedule` (`50`) |
| `withdraw_vested(id) -> i128` | freelancer | Withdraw vested-but-unwithdrawn pay from a `Funded` stream; completes the escrow when fully vested. Emits `("stream_wd", id) -> amount` |
| `stop_stream(id)` | client | Stop the stream: vested-but-unwithdrawn to the freelancer, unvested remainder refunded, escrow `Cancelled`. Emits `("stream_st", id) -> (to_freelancer, to_client)` |
| `vested(id)`, `get_stream(id)` | - | Vested amount and the `Stream { start, end, withdrawn, stopped_at }` schedule. Vesting is linear in 256-bit arithmetic; after a stream extension it uses the pinned `StreamBaseline { vested_at_accept, accepted_at }` side entry so already-vested value stays vested and the remaining value vests linearly from `accepted_at` to `Stream.end` |
| `propose_stream_extension(id, proposer, new_amount, new_end)` | client or freelancer | Propose extending a `Funded`, non-stopped, non-frozen stream (`PAUSE_CREATE` gate, `InvalidStatus` otherwise); requires `new_amount >= amount`, `new_end > max(end, now)` and a new vesting window of >= 1 hour (`InvalidSchedule`), `new_amount <= MAX_ESCROW_TOTAL` (`InvalidAmount`). Replaces any pending proposal. Emits `("strm_extp", id) -> (proposer, new_amount, new_end)` |
| `accept_stream_extension(id, acceptor)` | the other party | Apply the pending `StreamExtension` (`Unauthorized` on self-acceptance, `SettlementMismatch` if none pending), re-validating the schedule against the current time. Pins the vested-at-accept baseline in a side entry (the `Stream` layout is unchanged apart from `end`); a larger amount grows `total_amount` and `milestones[0].amount` and returns the escrow to `Created` until topped up with `deposit_funds` (fresh funding window, liability unchanged until deposit). Emits `("strm_ext", id) -> (old_amount, new_amount, new_end, vested_at_accept)` |
| `get_stream_extension(id)` | - | Pending `StreamExtension { proposer, new_amount, new_end }`, if any |
| `vested(id)`, `get_stream(id)` | - | Vested amount (`amount * (min(now, stop_or_end) - start) / (end - start)`, overflow-safe; zero before an optional cliff) and the `Stream { start, end, withdrawn, stopped_at }` schedule |
| `deposit_funds(id, amount)` | client | Transfer tokens into escrow after freelancer acceptance (status must be `Created`, cannot exceed total) |
| `deposit_from(id, funder, amount)` | funder | Any address funds an accepted escrow (same checks as `deposit_funds`); contributions are tracked per funder (max 10, else `TooManyFunders` (`34`)) and refunds from `cancel_contract` / the client share of a dispute are split pro-rata among funders, rounding remainder to the largest funder. `deposit` event payload is `(funder, amount)` |
| `withdraw_deposit(id, funder, amount)` | funder | Withdraw part or all of a funder's own contribution while the escrow is `Created` (not frozen, gated by `PAUSE_DEPOSIT`); rejects `amount <= 0` or above the funder's contribution with `InvalidAmount`, removes the funder at zero, reduces `funded_amount` and liability, and clears any pending settlement proposal. Emits `("wd_dep", id) -> (funder, amount, funded_amount)` |
| `set_team_split(id, payees)` | freelancer | Configure 1-5 fixed-bps payee shares (sum 10,000) while `Created` and before any deposit (`InvalidSplitConfig` (`27`) otherwise); emits `("team", id) -> len` |
| `release_milestone(id, index)` | client | Pay the milestone to the team split if set, otherwise the freelancer (or their payout address). Returns `Unauthorized` (`3`) when release approvers are configured (use `approve_release`) |
| `set_approvers(id, approvers, threshold)` | client | Configure M-of-N release approvers while `Created` and before any deposit (`InvalidStatus` (`10`) otherwise, including stream escrows); requires `1 <= threshold <= len <= 7`, no duplicates, and excludes the freelancer and the contract (`InvalidPanel` (`31`) otherwise); emits `(1, "approvers", id) -> ApproversSetEvent { count, threshold }` |
| `approve_release(id, index, approver)` | configured approver | Record `approver`'s sign-off for milestone `index` in `Approvals(id, index)`; repeat approvals from the same approver are a no-op and count once; the approval reaching `threshold` clears approvals and pays the milestone through the same `release_milestone` path (sequential order, fee and team split apply). Non-approvers get `Unauthorized`, unconfigured escrows get `Unauthorized`, out-of-order sequential milestones get `OutOfOrder` (`28`). Emits `(1, "approval", id) -> ApprovalEvent { index, approver, approvals, threshold }` plus the usual `release`/`complete` events. Approvals are cleared on release and when a dispute opens; `claim_milestone` after the review window is unaffected |
| `get_approvers(id)`, `get_approval_threshold(id)`, `get_approvals(id, index)` | - | Reads for the configured approver list, threshold (`0` when unset) and current pending approvals |
| `set_payout_address(id, payout)` | freelancer | Route payouts to a separate address; `Created`/`Funded` only, not during dispute |
| `create_contract_with_review(client, freelancer, token, milestone_amounts, review_window_secs) -> u64` | client | `create_contract` with a custom review window (1 hour to 30 days, else `InvalidReviewWindow` (`41`)); other create calls use the 7-day default |
| `submit_milestone(id, index)` | freelancer | Mark a `Pending` milestone of a `Funded` escrow as delivered (its unpaid amount must be covered by the uncommitted balance); emits `(1, "submit", id) -> SubmitEvent { index, submitted_at }` |
| `claim_milestone(id, index)` | freelancer | Auto-release a submitted milestone once `now >= submitted_at + review_window` (`ReviewWindowActive` (`43`) before, `MilestoneNotSubmitted` (`42`) if not submitted); not while `Disputed`; also after a cancel. Emits `(1, "claim", id) -> ClaimEvent { index, amount }` and a `release` event |
| `get_milestone_status(id, index)`, `get_submitted_at(id, index)`, `get_review_window(id)` | - | `MilestoneStatus { Pending, Submitted, Released }`, submission time and review window |
| `release_partial(id, index, amount)` | client | Pay part of a milestone (`InvalidAmount` if `amount <= 0` or above the remaining amount, `InsufficientFunds` if not enough is held); when fully paid the milestone is released. `release_milestone` / `release_milestones` pay only the remaining amount. Returns `Unauthorized` (`3`) when release approvers are configured. Emits `(1, "rel_part", id) -> PartialReleaseEvent { index, amount, remaining }` |
| `release_milestones(id, indices) -> i128` | client | Release several milestones in one call (all-or-nothing, one payout, one save); emits a `release` event per milestone plus `(1, "rel_batch", id) -> BatchReleaseEvent { count, total }`; `DuplicateIndex` (`29`) on repeated indices. Returns `Unauthorized` (`3`) when release approvers are configured |
| `pay_bonus(id, amount)` | client | Transfer a tip/bonus directly client → freelancer (Funded or Completed escrows) |
| `open_dispute(id, caller)` | client or freelancer | Post a refundable bond of `max(DISPUTE_BOND_MIN, total * DISPUTE_BOND_BPS / 10_000)` (`DISPUTE_BOND_BPS = 200`, `DISPUTE_BOND_MIN = 0`) and freeze the escrow pending resolution (increments `disputes_opened`) |
| `resolve_dispute(caller, id, freelancer_bps, bond_to_opener)` | admin or Resolver | Split the held balance; the freelancer share follows the team split (records dispute win/loss outcomes based on 5,000 bps threshold); the resolver cannot be the escrow's client or freelancer; the dispute bond is never part of the split — it returns to the opener when `bond_to_opener`, otherwise goes to the counterparty (panel settlements return it to the opener only if the split favours them) |
| `set_panel(members, threshold)` | admin | Replace the arbiter panel (1 <= threshold <= len <= 7, unique members, else `InvalidPanel` (`31`)); emits `("panel",) -> (len, threshold)` |
| `resolve_expired_dispute(id)` | anyone | Permissionless escape hatch for a stalled dispute: once `now >= opened_at + DISPUTE_TIMEOUT_SECS` (30 days from `open_dispute`) it settles the escrow 50/50 (5,000 bps to the freelancer, rounding remainder to the client) and returns the bond to its opener. `NotExpired` (`36`) before the deadline, `InvalidStatus` (`10`) when the escrow is not `Disputed`. Works while the escrow is frozen and while the contract is paused; emits the normal `resolved` event plus the `dsp_tmo` timeout marker and leaves the win/loss `Outcomes` counters unchanged |
| `vote_resolution(member, id, freelancer_bps)` | panel member | Vote a split on a disputed escrow; re-votes replace earlier ones, parties cannot vote, only current members are tallied. When `threshold` members agree the escrow settles like `resolve_dispute` and one `(1, "vote", id) -> PanelVoteTallyEvent { voter, freelancer_bps }` event per counted vote is emitted |
| `propose_amendment(id, proposer, new_amounts) -> u32` | client or freelancer | Propose new amounts for the existing milestones (same count, released milestones unchanged else `MilestoneAlreadyReleased` (`12`)); returns the nonce. Emits `("amend_p", id) -> (proposer, nonce)` |
| `accept_amendment(id, acceptor, nonce)` | the other party | Apply it (`SettlementMismatch` (`48`) for a missing/stale nonce): excess funding is refunded to the client, a larger total returns the escrow to `Created` until topped up. Emits `("amended", id) -> (old_total, new_total, refunded)` |
| `get_amendment(id)` | - | Pending `Amendment { proposer, new_amounts, nonce }` |
| `propose_change_order(id, amounts)` | client | Propose extra milestones for a `Created`/`Funded`/`Completed` escrow (`existing + new <= 20`, else `InvalidMilestones`); stream escrows return `InvalidStatus` |
| `accept_change_order(id) -> (u32, i128)` | freelancer | Append the proposed milestones, grow `total_amount` and reopen the escrow as `Created` (needs funding; a fresh funding window starts); emits `("chg_ord", id) -> (added_count, added_total)`. A rating already issued stays issued, so `issue_reputation` remains blocked for that escrow. Stream escrows return `InvalidStatus` |
| `reject_change_order(id)` / `get_change_order(id)` | freelancer / - | Drop / read the pending proposal (`ChangeOrderNotFound` (`37`) if none); rejection is gated by `PAUSE_CREATE` (`Paused`) and the per-escrow freeze (`EscrowFrozen`) |
| `set_terms(id, terms_hash, milestone_hashes)` | client | Commit a 32-byte terms hash and 0 or one spec hash per milestone (`InvalidMetadata` (`38`) otherwise); only while `Created` with nothing deposited (frozen afterwards, `InvalidStatus`); emits `(1, "terms", id) -> TermsEvent { terms_hash }` |
| `set_milestone_due(id, dates)` | client | Commit optional per-milestone due dates (empty clears): one strictly increasing, strictly future timestamp per milestone or `InvalidMetadata` (`38`); only while `Created` with nothing deposited (`InvalidStatus` otherwise), gated by `PAUSE_CREATE` and freezes; clearing or changing dates clears any freelancer acknowledgement; emits `("m_due", id) -> dates` |
| `accept_milestone_due(id)` | freelancer | Acknowledge the current due date schedule so `reclaim_overdue` becomes available; requires configured dates (`InvalidMetadata` (`38`)), gated by `PAUSE_CREATE` and freezes; emits `("m_ack", id) -> ()` |
| `get_milestone_due(id, index)`, `is_milestone_due_acked(id)` | - | Due date for a milestone (if any) and whether the freelancer acknowledged the current schedule |
| `reclaim_overdue(id, index)` | client | Refund an overdue, unsubmitted milestone's unpaid amount pro-rata to its funders (`InvalidStatus` until the freelancer acknowledged the dates; `NotExpired` (`36`) until `now > due`; `InvalidMetadata` (`38`) without a deadline); cancels the escrow once nothing outstanding remains; gated by `PAUSE_CANCEL` and freezes; emits `("reclaim", id) -> (index, refund)` |
| `deliver(id, index, delivery_hash)` | freelancer | Record/overwrite a milestone's delivery hash until it is released; emits `(1, "deliver", id) -> DeliverEvent { index, delivery_hash }` |
| `set_milestone_due(id, dates)` | client | Commit 0 or one strictly increasing ledger-timestamp due date per milestone (`InvalidMetadata` (`38`) otherwise) while `Created` with nothing deposited (`InvalidStatus` (`10`) otherwise); gated by `PAUSE_CREATE` and the freeze; emits `("m_due", id) -> dates` |
| `get_milestone_due(id, index)` | - | Due date agreed for a milestone, if any |
| `reclaim_overdue(id, index)` | client | Refund the unpaid amount of a milestone whose due date passed (`NotExpired` (`36`) at or before it) and was never submitted (`InvalidStatus` (`10`)); clears the milestone from totals and cancels the escrow when nothing remains outstanding. Gated by `PAUSE_CANCEL` and the freeze; emits `("reclaim", id) -> (index, refund)` |
| `submit_evidence(id, caller, evidence_hash)` | client or freelancer | Submit a 32-byte dispute evidence hash on a `Disputed` escrow, at most `MAX_EVIDENCE_PER_PARTY` (`5`) per party (`InvalidAmount` (`8`) beyond); gated by `PAUSE_DISPUTE` and the freeze; emits `(1, "evidence", id) -> EvidenceEvent { submitter, evidence_hash, submitted_at }` |
| `get_evidence(id)` | - | Submitted `(submitter, hash, submitted_at)` evidence entries in submission order (cleared on settlement) |
| `expire_unfunded(id)` | anyone | After the 14-day funding window (`FUNDING_WINDOW_SECS`), cancel an escrow still `Created` with nothing released and refund any partial deposit to its funders; emits `("expired", id) -> refund`. `NotExpired` (`36`) before the deadline |
| `request_cancel(id)` / `withdraw_cancel_request(id)` | client | Start or withdraw the 3-day notice before cancelling a `Funded` escrow; submits remain allowed during the notice |
| `cancel_contract(id)` | client | `Created` escrows cancel immediately; `Funded` escrows require an expired cancellation request. Refunds unreleased funds while funds backing submitted milestones stay claimable by the freelancer |
| `propose_settlement(id, proposer, freelancer_amount)` / `withdraw_settlement(id, proposer)` | client or freelancer | Propose (or withdraw, including after expiry) a split of the held balance (`0..=funded-released`, else `InvalidAmount`) on a `Created`/`Funded`/`Disputed` escrow; proposals expire after `SETTLEMENT_VALID_SECS` (7 days), any later deposit or release invalidates them, and re-proposing replaces any earlier (including expired) proposal. Emits `("settle_p", id) -> (proposer, freelancer_amount)` |
| `accept_settlement(id, acceptor, freelancer_amount)` | the other party | Accept by echoing the amount (`SettlementMismatch` (`48`) on self-accept, missing proposal, different amount, or after `created_at + SETTLEMENT_VALID_SECS`); pays both sides, returns any dispute bond and closes the escrow as `Resolved` without the admin. Emits `("settled", id) -> (to_freelancer, to_client)` |
| `get_settlement(id)` | - | Pending `SettlementProposal { proposer, freelancer_amount, created_at }` (still returns expired records; check `now <= created_at + SETTLEMENT_VALID_SECS`) |
| `resign(id)` | freelancer | Resign from a `Created`/`Funded` escrow: on a `Funded` stream, vested-but-unwithdrawn pay goes to the freelancer first, the stream is stopped (`stopped_at` set), and only the unvested remainder returns to the client; otherwise all unreleased funds return to the client (released milestones stay paid). Escrow `Cancelled`; emits `("resign", id) -> refunded` |
| `was_resigned(id)` | - | Whether the escrow ended by freelancer resignation (vs client cancellation) |
| `issue_reputation(id, rating)` | client | Rate a completed or resolved job (1-5), once |
| `rate_client(id, rating)` | freelancer | Rate the client of a completed or resolved job (1-5), once, when `released_amount >= MIN_REPUTATION_VALUE` (`BelowReputationThreshold` (`30`) otherwise); emits `("rep_cli", id) -> (client, rating)` |
| `void_rating(id, reason)` | admin | Void a fraudulent rating, reverse reputation and emit audit trail |
| `sweep_surplus(token, to) -> i128` | admin | Sweep untracked token surplus above aggregate escrow liabilities (`NoSurplus` (`21`) if none) |
| `freeze_escrow(id, reason)` / `unfreeze_escrow(id)` / `is_frozen(id)` | admin / admin / - | Freeze a single escrow: party mutations return `EscrowFrozen` (`22`); `resolve_dispute` still works |
| `compact_escrow(id)` | anyone | Replace a terminal escrow with a compact `EscrowReceipt` (emits `("compact", id)`). `Cancelled` any time; `Completed`/`Resolved` only after the rating or `THIRTY_DAYS_IN_LEDGERS` after closing, otherwise `NotCompactable` (`25`) |
| `schedule_upgrade(wasm_hash)` / `cancel_upgrade()` / `execute_upgrade()` | admin | Time-locked WASM upgrade: scheduling stores `PendingUpgrade { wasm_hash, eta = now + UPGRADE_DELAY_SECS (48h) }` (re-scheduling restarts the delay; all-zero `wasm_hash` rejected with `InvalidMetadata` (`38`)); `execute_upgrade` fails with `UpgradeNotReady` (`40`) before `eta` and `NoPendingUpgrade` (`39`) if nothing is scheduled, then installs the code and bumps `version()`. Events: `("upg_sched",) -> (wasm_hash, eta)`, `("upg_cncl",) -> wasm_hash`, `("upgraded",) -> (wasm_hash, new_version)` |
| `get_pending_upgrade()`, `version()` | - | Pending upgrade (if any) and on-chain code version (`1` until the first upgrade) |
| `propose_admin(new_admin)` / `accept_admin()` / `cancel_admin_proposal()` | admin / nominee / admin | Two-step admin rotation (works while paused): propose (`InvalidAdmin` (`45`) for the current admin; overwrites a pending nomination), the nominee accepts, or the admin cancels (`NoPendingAdmin` (`46`) if none). Events: `("adm_prop",) -> (current, new)`, `("adm_acc",) -> (old, new)`, `("adm_cncl",) -> cancelled` |
| `get_pending_admin()` | - | Pending admin nominee, if any |
| `emergency_withdraw(id, caller)` | client or freelancer | After a continuous pause of `EMERGENCY_EXIT_DELAY_SECS` (30 days) unwind a `Created`/`Funded`/`Disputed` escrow: unreleased funds return to the client/funders (submitted milestones go to the freelancer); `Disputed` splits 50/50 with the remainder to the client and returns the dispute bond; ends `Cancelled`. `EmergencyExitNotAvailable` (`47`) before the delay or while unpaused. Emits `("emerg", id) -> (to_client, to_freelancer)`. Re-pausing restarts the clock (the admin can delay, but not block, an exit only by keeping the contract unpaused) |
| `get_paused_at()` | - | Timestamp at which the current pause began |
| `set_paused(caller, paused)` / `is_paused()` | admin or Pauser / - | Circuit breaker for all mutations |
| `set_max_open_escrows(max)` | admin | Cap the number of concurrently open (non-terminal) escrows per client; `0` (default) means unlimited. Emits `("max_open",) -> max` |
| `get_open_escrows(client)` | - | Number of currently open escrows created by `client` |
| `recount_open_escrows(client, start, limit)` | anyone | Recompute a legacy client's open-escrow count from its party index in pages of at most 50 (`ESCROW_INDEX_PAGE_SIZE`). Resumable and idempotent; the final page writes `OpenCount` and emits `("recount",) -> open_count` |
| `set_fee(fee_bps, treasury)` | admin | Protocol fee on freelancer-side payouts (releases, claims, the freelancer share of disputes/settlements), capped at `MAX_FEE_BPS = 500` (`FeeTooHigh` (`49`) above); each escrow snapshots the rate at creation, so later changes never apply to it. Refunds are fee-free. Emits `("fee_set",) -> (fee_bps, treasury)`; `ReleaseEvent.fee` reports the fee per release |
| `get_fee_config()`, `get_escrow_fee(id)` | - | `(fee_bps, Option<treasury>)` and an escrow's snapshotted rate |
| `set_token_allowed(token, allowed)` / `is_token_allowed(token)` | admin / - | Add or remove a settlement token from the allowlist (persistent `AllowedToken(Address)` with TTL extension; rejects the contract's own address with `InvalidParties`). Removing a token does not block settlement of existing escrows. Emits `("tok_allow",) -> (token, allowed)` |
| `set_allowlist_enabled(enabled)` / `is_allowlist_enabled()` | admin / - | Opt-in toggle for token-allowlist enforcement (`false` by default). When enabled, all escrow creation paths (`create_contract`, `create_contract_with_review`, `create_contract_sequential`, `create_and_fund`, `create_stream`, `create_stream_with_cliff`) reject unlisted tokens with `InvalidParties`. Emits `("allowlist",) -> enabled` |
| `set_pause_flags(caller, flags)` / `get_pause_flags()` | admin or Pauser / - | Granular pause bitmask: `PAUSE_CREATE = 1` (create/configure), `PAUSE_DEPOSIT = 2`, `PAUSE_RELEASE = 4` (releases, claims, bonuses, deliveries), `PAUSE_DISPUTE = 8`, `PAUSE_CANCEL = 16` (cancel, resign, settlement, expiry), `PAUSE_REPUTATION = 32` (ratings), `PAUSE_ALL = 63`; other bits return `InvalidAmount`. `set_paused(true)` sets `PAUSE_ALL`, `false` clears; `is_paused()` is true iff any flag is set. Emits `("pause",) -> flags` |
| `grant_role(role, account)` / `revoke_role(role, account)` | admin | Grant or revoke a `Pauser` or `Resolver` role (`RoleUnchanged` (`33`) if no change); emits `("role_set", role) -> (account, true\|false)` |
| `has_role(role, account)` | - | Role membership; the admin implicitly holds every role |
| `get_contract(id)`, `get_rating(id)`, `contract_count()`, `get_reputation(addr)`, `get_outcomes(addr)`, `get_admin()`, `version()` | - | Reads |
| `get_bonus(id)`, `get_bonus_total(freelancer)` | - | Reads for cumulative bonus amounts |
| `get_milestone_paid(id, index) -> i128` | - | Amount paid so far on a milestone (its full amount once released) |
| `next_releasable(id) -> Option<u32>` | - | Lowest unreleased milestone index (`None` when all released) |
| `migrate_escrows(ids) -> u32` | anyone | Eagerly move up to 50 legacy `Contract(id)` entries to the versioned `ContractV(id)` envelope (`InvalidAmount` above 50); already-migrated/unknown ids are skipped; returns the number migrated. Legacy entries are otherwise migrated lazily by their first mutation; reads never write |
| `get_client_escrows(client, start, limit)`, `get_freelancer_escrows(freelancer, start, limit)` | - | Escrow ids per party in creation order; `limit` clamped to 50 (`ESCROW_INDEX_PAGE_SIZE`), zero limit or out-of-range start returns empty. Stored in pages of at most 50 ids; escrows created before this index are not backfilled |
| `count_client_escrows(client)`, `count_freelancer_escrows(freelancer)` | - | Number of indexed escrows per party |
| `get_milestone(id, index)` | - | Single milestone; `MilestoneNotFound` when out of range |
| `get_escrow_summary(id)` | - | Status and derived balances (`held`, `remaining_to_fund`, milestone counts, next unreleased index, whether the held balance covers it) |
| `get_escrow_summaries(ids)` | - | Up to 25 summaries; unknown ids skipped, larger batches return `InvalidAmount` |
| `get_team_split(id)` | - | Configured team split (empty if unset) |
| `get_reputation_score(addr) -> Option<u32>` | - | Value-weighted average rating ×100 (e.g. `437` = 4.37), rounded half up; `None` without eligible ratings |
| `get_weighted_reputation(addr)` | - | `WeightedReputation { weighted_rating_sum, weight_total, rated_contracts }` (weight = released amount) |
| `get_client_reputation(addr)` | - | Client reputation accumulated from freelancer ratings |
| `get_terms(id)`, `get_delivery(id, index)` | - | Committed terms/spec hashes and recorded delivery hashes |
| `get_fund_by(id) -> u64` | - | Funding deadline (ledger timestamp; `0` if none) |
| `get_dispute_bond(id) -> Option<(Address, i128)>` | - | Opener and amount of the bond held for a disputed escrow |
| `get_funders(id)` | - | Map of funder -> contribution |
| `get_panel()`, `get_votes(id)` | - | Current arbiter panel and the votes on a disputed escrow (cleared after settlement) |
| `get_receipt(id) -> Option<EscrowReceipt>` | - | Receipt of a compacted escrow; any entrypoint that loads a compacted escrow returns `EscrowCompacted` (`26`) |
| `get_payout_address(id)` | - | Payout address for an escrow (falls back to the freelancer) |
| `get_liability(token)` | - | Aggregate amount held for live escrows in `token` |

### Status flow

Status transitions are centrally validated by a guarded state machine:
- `Created -> Funded`
- `Created -> Completed` (when milestones are released directly from Created)
- `Funded -> Completed`
- `Created | Funded -> Disputed`
- `Disputed -> Resolved`
- Client cancellation: `Created -> Cancelled` immediately, or `Funded -> Cancelled` after a request has aged `CANCEL_NOTICE_SECS` (3 days)
- `Funded | Completed -> Created` only through `accept_change_order` (a dedicated, separately guarded reopen), and `Funded -> Created` through `accept_amendment` when the new total exceeds the funding

Any other status transition returns `EscrowError::InvalidTransition` (`20`). Attempting to `deposit_funds` on an already `Funded` contract returns `EscrowError::InvalidStatus` (`1`) up front.

Resolved jobs allow reputation rating; dispute outcomes and cancellation metrics are tracked in persistent `Outcomes`.

During a funded escrow's cancellation notice, the freelancer can continue
submitting milestones. Funds backing submitted milestones remain committed to
the freelancer when the client completes cancellation. Withdrawing the request
removes its timestamp, so a later request starts a new notice period.

Bonuses are allowed while an escrow is `Funded` or `Completed`; they do not change the escrow status or accounting.

### Storage TTL policy

Persistent entries are extended to `PERSISTENT_TTL_EXTEND` (~30 days of ledgers) whenever they are written and their TTL is below `PERSISTENT_TTL_THRESHOLD` (~1 day). Every mutating entry point also bumps the contract instance (admin, counters, flags), so normal activity on any escrow keeps the instance alive. Reads never extend TTLs. Anyone can pay to keep quiet state alive:

| Function | Auth | Description |
| --- | --- | --- |
| `extend_escrow_ttl(id)` | anyone | Extend an escrow entry (or its receipt) and all of its existing side entries; `ContractNotFound` if missing |
| `extend_escrows_ttl(ids)` | anyone | Extend up to `MAX_MIGRATE_BATCH` (50) escrows in one call; skips unknown ids and returns how many were extended (`InvalidAmount` above 50) |
| `extend_escrows_ttl(ids)` | anyone | Same as `extend_escrow_ttl` for up to `MAX_MIGRATE_BATCH` (50) ids per call (`InvalidAmount` above that); unknown ids are skipped; returns how many escrows were extended |
| `extend_reputation_ttl(addr)` | anyone | Extend an address's reputation, weighted reputation, client reputation, outcomes and bonus totals |
| `extend_party_ttl(party, start_page, max_pages)` | anyone | Extend a party's client/freelancer escrow counts, open-escrow counter and up to `max_pages` (capped at 10) client/freelancer index pages from `start_page`; missing pages are ignored |

### Arithmetic

All amount, id and counter arithmetic is checked and fails with `ArithmeticOverflow` (`17`) instead of panicking. Basis-point splits use the overflow-free `mul_bps(amount, bps) = (amount / D) * bps + ((amount % D) * bps) / D` (`D = 10_000`), which equals `floor(amount * bps / D)` for any `amount`.

### Token transfers

Every transfer into or out of the contract (deposits, releases, refunds, dispute splits and bonds, sweeps) is balance-delta checked: the contract's balance must change by exactly the requested amount, otherwise the call fails with `TransferAmountMismatch` and fully reverts. Fee-on-transfer, rebasing and no-op tokens are therefore rejected rather than silently under-collateralising other escrows of the same token.

### Events

Core lifecycle events are versioned and structured: escrow events use topics
`(EVENT_SCHEMA_V = 1, symbol, id)` and global events `(1, symbol)`, with one
`#[contracttype]` payload struct per event so indexers need not call `get_contract`.

| Event | Topic | Payload | Emitted when |
| --- | --- | --- | --- |
| init | `(1, "init")` | `admin: Address` | `initialize` |
| paused | `(1, "paused")` | `bool` | `set_paused` |
| created | `(1, "created", id)` | `CreatedEvent { client, freelancer, token, total, milestone_count }` | `create_contract`, `create_contract_sequential`, `create_and_fund` |
| accepted | `(1, "accepted", id)` | `true` | `accept_escrow` (first acceptance), `create_and_fund` |
| deposit | `(1, "deposit", id)` | `DepositEvent { from, amount, funded_amount, status }` | `deposit_funds`, `deposit_from`, `create_and_fund` |
| release | `(1, "release", id)` | `ReleaseEvent { index, amount, to, released_amount, status, fee }` | `release_milestone`, `release_milestones` (one per milestone), `approve_release` (threshold-reaching approval) |
| complete | `(1, "complete", id)` | `CompletedEvent { released_amount }` | exactly once, when the last milestone is released (single, batch or partial release) |
| dispute | `(1, "dispute", id)` | `DisputeEvent { by, status, bond }` | `open_dispute` |
| resolved | `(1, "resolved", id)` | `ResolvedEvent { to_freelancer, to_client, status, bond_recipient, bond }` | `resolve_dispute`, panel settlement, `resolve_expired_dispute` |
| can_req | `(1, "can_req", id)` | `CancelRequestEvent { requested_at }` | `request_cancel` |
| can_wd | `(1, "can_wd", id)` | `CancelRequestWithdrawnEvent { requested_at }` | `withdraw_cancel_request` |
| dsp_tmo | `(1, "dsp_tmo", id)` | `DisputeTimeoutEvent { opened_at, split_bps }` | `resolve_expired_dispute` only (emitted alongside `resolved`; never by `resolve_dispute` or panel settlement) |
| cancel | `(1, "cancel", id)` | `CancelEvent { refund, to, status }` (`to` is the client of record; see `refund` for per-recipient amounts) | `cancel_contract` |
| refund | `(1, "refund", id)` | `RefundEvent { to, amount }` | each refund transfer in `refund_funders` / `refund_funders_shrink` (cancel, stop_stream, accept_settlement, resign, resolve paths, unfunded expiry/withdraw) |
| rep | `(1, "rep", id)` | `ReputationEvent { freelancer, rating, completed_contracts, total_rating, weight }` | `issue_reputation` |
| submit | `(1, "submit", id)` | `SubmitEvent { index, submitted_at }` | `submit_milestone` |
| claim | `(1, "claim", id)` | `ClaimEvent { index, amount }` | `claim_milestone` |
| rel_part | `(1, "rel_part", id)` | `PartialReleaseEvent { index, amount, remaining }` | `release_partial` |
| rel_batch | `(1, "rel_batch", id)` | `BatchReleaseEvent { count, total }` | `release_milestones` |
| deliver | `(1, "deliver", id)` | `DeliverEvent { index, delivery_hash }` | `deliver` |
| bonus | `(1, "bonus", id)` | `BonusEvent { amount, cumulative }` | `pay_bonus` |
| terms | `(1, "terms", id)` | `TermsEvent { terms_hash }` | `set_terms` |
| approvers | `(1, "approvers", id)` | `ApproversSetEvent { count, threshold }` | `set_approvers` |
| approval | `(1, "approval", id)` | `ApprovalEvent { index, approver, approvals, threshold }` | `approve_release` (one per new approval) |
| chg_prop | `(1, "chg_prop", id)` | `ChangeOrderProposedEvent { added, added_total }` | `propose_change_order` |
| chg_ord | `(1, "chg_ord", id)` | `ChangeOrderAcceptedEvent { added, added_total }` | `accept_change_order` |
| chg_rej | `(1, "chg_rej", id)` | `ChangeOrderRejectedEvent { id }` | `reject_change_order` |
| m_due | `(1, "m_due", id)` | `MilestoneDueEvent { dates }` | `set_milestone_due` |
| reclaim | `(1, "reclaim", id)` | `MilestoneReclaimedEvent { index, refund }` | `reclaim_overdue` |
| payout | `(1, "payout", id)` | `PayoutAddressEvent { previous, payout }` | `set_payout_address` |
| team | `(1, "team", id)` | `TeamSplitEvent { payees }` | `set_team_split` |
| seq | `(1, "seq", id)` | `SequentialEvent { sequential }` | `create_contract_sequential` |
| frozen | `(1, "frozen", id)` | `FrozenEvent { reason }` | `freeze_escrow` |
| unfrozen | `(1, "unfrozen", id)` | `UnfrozenEvent { id }` | `unfreeze_escrow` |
| compact | `(1, "compact", id)` | `CompactedEvent { id }` | `compact_escrow` |
| migrated | `(1, "migrated")` | `MigratedEvent { migrated }` | `migrate_escrows` (when at least one entry moves) |
| rep_cli | `(1, "rep_cli", id)` | `ClientRatingEvent { client, rating }` | `rate_client` |
| rep_void | `(1, "rep_void", id)` | `RatingVoidedEvent { freelancer, rating, reason }` | `void_rating` |
| voted | `(1, "voted", id)` | `PanelVoteEvent { member, freelancer_bps }` | `vote_resolution` |
| vote | `(1, "vote", id)` | `PanelVoteTallyEvent { voter, freelancer_bps }` | `vote_resolution`, one per counted vote on settlement |
| adm_prop | `(1, "adm_prop")` | `AdminProposedEvent { current, new_admin }` | `propose_admin` |
| adm_acc | `(1, "adm_acc")` | `AdminAcceptedEvent { old_admin, new_admin }` | `accept_admin` |
| adm_cncl | `(1, "adm_cncl")` | `AdminCancelledEvent { pending }` | `cancel_admin_proposal` |
| role_set | `(1, "role_set")` | `RoleSetEvent { role, account, member }` | `grant_role`, `revoke_role` |
| pause | `(1, "pause")` | `PauseFlagsEvent { flags }` | `set_pause_flags` |
| fee_set | `(1, "fee_set")` | `FeeSetEvent { fee_bps, treasury }` | `set_fee` |
| fee_sched | `(1, "fee_sched")` | `FeeScheduledEvent { fee_bps, treasury, eta }` | `schedule_fee_change` |
| fee_cncl | `(1, "fee_cncl")` | `FeeCancelledEvent { fee_bps, treasury }` | `cancel_fee_change` |
| fee_exec | `(1, "fee_exec")` | `FeeExecutedEvent { fee_bps, treasury }` | `execute_fee_change` |
| max_open | `(1, "max_open")` | `MaxOpenEscrowsEvent { max }` | `set_max_open_escrows` |
| tok_allow | `(1, "tok_allow")` | `TokenAllowedEvent { token, allowed }` | `set_token_allowed` |
| allowlist | `(1, "allowlist")` | `AllowlistEnabledEvent { enabled }` | `set_allowlist_enabled` |
| panel | `(1, "panel")` | `PanelEvent { member_count, threshold }` | `set_panel` |
| upg_sched | `(1, "upg_sched")` | `UpgradeScheduledEvent { wasm_hash, eta }` | `schedule_upgrade` |
| upg_cncl | `(1, "upg_cncl")` | `UpgradeCancelledEvent { wasm_hash }` | `cancel_upgrade` |
| upgraded | `(1, "upgraded")` | `UpgradedEvent { wasm_hash, new_version }` | `execute_upgrade` |
| sweep | `(1, "sweep")` | `SweepEvent { token, to, surplus }` | `sweep_surplus` |

Remaining feature-specific events keep their `(symbol,)` topics, e.g.:

| Event | Topic | Data |
| --- | --- | --- |

Bonus payments reuse the escrow's existing validation errors: a missing escrow `id`, an escrow in a disallowed state (`Disputed`, `Cancelled`, `Resolved`), a non-positive `amount`, an unauthorized caller (client auth required), and the pause gate all return the corresponding contract error.

### Reputation Governance & Audit Trail
- Ratings are recorded per escrow as `RatingRecord { freelancer, rating, issued_at, voided }`.
- Protocol admin can void fraudulent or collusive ratings via `void_rating(id, reason)`, which subtracts the rating and 1 contract from the freelancer's reputation and emits `(1, "rep_void", id) -> RatingVoidedEvent { freelancer, rating, reason }`.
- Voided escrows remain flagged so they cannot be re-rated (`ReputationAlreadyIssued`). Attempting to void twice returns `EscrowError::RatingAlreadyVoided (19)`.
- Ratings issued before this audit trail upgrade have no `RatingRecord` and return `EscrowError::RatingNotFound (18)`.

### Stream escrows and disputes

Stream escrows keep their own `Stream { start, end, withdrawn, stopped_at }`
schedule. `create_stream_with_cliff` stores its optional cliff separately, so it
does not change the stored `Stream` layout. Before the cliff, vested value is
zero; from the cliff onward it follows the original linear `start..end`
schedule. Every stream payout also updates the escrow-wide `released_amount`.
`withdraw_vested` and `stop_stream` therefore keep
`funded_amount - released_amount` equal to the balance still held. For streams,
dispute settlement applies its agreed basis-point split to vested-but-unwithdrawn
funds; the remaining unvested balance is returned to the client.

Implemented behaviour (covered by the stream dispute tests):

- A dispute may be opened on a funded stream before or after any withdrawal.
- `resolve_dispute` / `vote_resolution` split only the still-held balance at
  0..=10 000 bps; for streams, the split applies to the vested-but-unwithdrawn
  balance and the unvested remainder is refunded to the client. Pay already
  withdrawn is never paid twice, refunded again or lost.
- `Stream.withdrawn` keeps recording only `withdraw_vested` payouts; resolution
  does not rewrite the schedule, and `stopped_at` stays `None`.
- `withdraw_vested` and `stop_stream` return `InvalidStatus` while the escrow is
  `Disputed` (and after it is terminal): a disputed stream is settled only
  through the dispute path.
- Freelancer `resign` on a `Funded` stream pays `stream_vested - withdrawn` to
  the freelancer side with `pay_out`, refunds only the unvested remainder to the
  funders, sets `stopped_at` (freezing the schedule), and cancels the escrow.
- Stream escrows reject change orders: `propose_change_order` and
  `accept_change_order` both return `InvalidStatus`, leaving milestones, totals,
  status, funded/released balances and the stream schedule untouched.
- A running stream can be extended by mutual consent without cancelling it
  (preserving reputation history and party indexes): `propose_stream_extension`
  and `accept_stream_extension` pin a `StreamBaseline` side entry so vested
  value at acceptance is never reduced while the remaining value vests linearly
  from acceptance to `new_end`. A larger amount reopens the escrow as `Created`
  until topped up; both side keys are refreshed by `extend_escrow_ttl` and
  reclaimed by `compact_escrow`.

### Per-client open-escrow cap

`set_max_open_escrows(max)` (admin-only) limits how many non-terminal escrows a
single client may hold at once:

- `0` is the default and means unlimited, so behaviour is unchanged until an
  admin sets a cap.
- Only the escrow's `client` (the creator recorded by `build_escrow`) is
  counted; freelancers and third-party funders never own counter entries.
- Every creation entry point (`create_contract`, `create_contract_with_review`,
  `create_contract_sequential`, `create_and_fund`, `create_stream`) checks the
  cap before writing anything and increments the client's count exactly once on
  success. A client at the cap gets `InvalidStatus` (the error enum is at its
  50-case limit, so the closest existing code is reused); a failed creation
  leaves the count unchanged.
- The slot is released exactly once on every terminal transition: completion
  (`release_milestone`, `release_partial`, `release_milestones`,
  `claim_milestone`, `withdraw_vested`), `cancel_contract`, `expire_unfunded`,
  `resign`, `stop_stream`, `emergency_withdraw`, dispute settlement
  (`resolve_dispute`, `vote_resolution`) and `accept_settlement`. All of these
  share one close helper, and its decrement is clamped at zero, so a repeated or
  stale terminal call can never underflow the counter.
- `accept_change_order` reopens a `Completed` escrow as `Created`; it checks the
  cap again and increments the client's count when it reopens.
- `get_open_escrows(client)` returns the current count.

Escrows created before this feature have no counter entry: they read as zero,
and their eventual terminal transition decrements at zero, leaving the counter
unchanged. `recount_open_escrows(client, start, limit)` backfills the counter
from the client party index:

- Permissionless and bounded: each call scans at most
  `min(limit, ESCROW_INDEX_PAGE_SIZE)` (50) ids, counts only `Created`, `Funded`
  and `Disputed` escrows, and skips compacted ids.
- Resumable across calls via a persistent `OpenCountBackfill(client)` cursor
  `(next_start, open_so_far)`; repeating a completed step or calling again with
  the same `start` does not double-count.
- The final page writes `OpenCount` and removes the cursor; `get_open_escrows`
  and the cap check immediately reflect the backfilled count. That call emits
  `("recount",) -> open_count`.

### Change-order gates

`propose_change_order`, `accept_change_order` and `reject_change_order` are all
gated by `PAUSE_CREATE` and the per-escrow freeze (`EscrowFrozen`), so a pending
proposal cannot be created, accepted or withdrawn while the operation is paused
or the escrow is frozen. Stream escrows are rejected before any storage write.

### Milestone due dates and overdue reclaim

`set_milestone_due(id, dates)` (client-only) commits optional per-milestone due
dates as ledger timestamps. `dates` is either empty (clearing any deadlines) or
exactly one strictly increasing date per milestone, otherwise `InvalidMetadata`
(`38`). It may only be called while the escrow is `Created` with nothing
deposited; any other status returns `InvalidStatus` (`10`). Gated by
`PAUSE_CREATE` (`Paused`) and the per-escrow freeze (`EscrowFrozen`). It extends
the persistent storage TTL and emits `("m_due", id) -> dates`.

`get_milestone_due(id, index) -> Option<u64>` returns the agreed due date for a
milestone, or `None` when none was set.

`reclaim_overdue(id, index)` (client-only) reclaims a milestone whose agreed due
date has passed strictly (`now > due`; at or before the due date it returns
`NotExpired` (`36`)) and that the freelancer never submitted. The unpaid amount
is refunded to the escrow's funders and removed from `total_amount` and
`funded_amount`; a partially paid milestone refunds only the unpaid portion, and
the refund is clamped to the escrow's held balance. Submitted work can never be
reclaimed (`InvalidStatus` (`10`)), as can a stream escrow or an escrow outside
`Created`/`Funded`; a milestone with no due date returns `InvalidMetadata`
(`38`), a released or already reclaimed milestone returns
`MilestoneAlreadyReleased` (`12`), and an unknown index returns
`MilestoneNotFound` (`11`). Once no milestone remains outstanding, the escrow is
closed as `Cancelled` (refunding any leftover held balance). Gated by
`PAUSE_CANCEL` (`Paused`) and the per-escrow freeze (`EscrowFrozen`). Emits
`("reclaim", id) -> (index, refund)`.

### Dispute evidence

`submit_evidence(id, caller, evidence_hash)` lets either party (`client` or
`freelancer`) to a `Disputed` escrow record a 32-byte evidence hash (e.g. of a
file stored off-chain). Only the two parties may call it; any other caller gets
`Unauthorized` (`3`), and a non-`Disputed` escrow returns `InvalidStatus`
(`10`). Each party may submit at most `MAX_EVIDENCE_PER_PARTY` (`5`) hashes;
further submissions return `InvalidAmount` (`8`). Gated by `PAUSE_DISPUTE`
(`Paused`) and the per-escrow freeze (`EscrowFrozen`). Each submission extends
the evidence entry's persistent TTL and emits
`(1, "evidence", id) -> EvidenceEvent { submitter, evidence_hash, submitted_at }`.
Evidence is cleared when the dispute is settled.

`get_evidence(id) -> Vec<(Address, BytesN<32>, u64)>` returns submitted
`(submitter, hash, submitted_at)` entries in submission order; it is empty when
none was submitted or the evidence was cleared on settlement.

## Error catalog

| Code | Variant | Raised by |
| ---: | --- | --- |
| 1 | `AlreadyInitialized` | `initialize` |
| 2 | `NotInitialized` | any call before `initialize` |
| 3 | `Unauthorized` | `open_dispute` when caller is neither party |
| 4 | `Paused` | any mutating function while paused |
| 5 | `ContractNotFound` | any function with an unknown escrow id |
| 6 | `InvalidParties` | `create_contract` — client, freelancer or token equals the contract address, or client == freelancer; `set_payout_address` |
| 7 | `InvalidMilestones` | `create_contract` — zero milestones or more than 20 |
| 8 | `InvalidAmount` | non-positive amounts; `create_contract` total > `MAX_ESCROW_TOTAL`; `submit_evidence` beyond `MAX_EVIDENCE_PER_PARTY` |
| 9 | `OverFunded` | `deposit_funds` — would exceed the escrow total |
| 10 | `InvalidStatus` | operation not allowed in the current status; also used when a client already holds the configured maximum number of open escrows, for change orders on stream escrows, for `set_milestone_due` outside `Created`/unfunded, for `reclaim_overdue` on submitted work, stream or non-`Created`/`Funded` escrows, and for `submit_evidence` on a non-`Disputed` escrow |
| 11 | `MilestoneNotFound` | `release_milestone` |
| 12 | `MilestoneAlreadyReleased` | `release_milestone` |
| 13 | `InsufficientFunds` | `release_milestone` — not enough deposited yet |
| 14 | `InvalidSplit` | `resolve_dispute` — basis points > 10 000 |
| 15 | `InvalidRating` | `issue_reputation` — rating outside 1–5 |
| 16 | `ReputationAlreadyIssued` | `issue_reputation` — already rated this contract |
| 17 | `ArithmeticOverflow` | checked counter / ledger arithmetic |
| 18 | `RatingNotFound` | `void_rating` |
| 19 | `RatingAlreadyVoided` | `void_rating` |
| 20 | `InvalidTransition` | guarded status machine |
| 21 | `NoSurplus` | `sweep_surplus` |
| 22 | `EscrowFrozen` | party mutations on a frozen escrow; `freeze_escrow` twice |
| 23 | `AdminCannotBeParty` | `create_contract` — client or freelancer is the admin address |
| 24 | `MilestoneTooSmall` | `create_contract` — milestone amount < `MIN_MILESTONE_AMOUNT` (1 000 000) |
| 25 | `NotCompactable` | `compact_escrow` — escrow live, already compacted, or unrated within the grace period |
| 26 | `EscrowCompacted` | any entrypoint that loads a compacted escrow (`get_contract`, `get_escrow_summary`, `get_milestone`, `pay_bonus`, `rate_client`, `issue_reputation`, ...) |
| 27 | `InvalidSplitConfig` | `set_team_split` — bad length, zero/duplicate share, client/contract payee, or sum != 10 000 |
| 28 | `OutOfOrder` | `release_milestone` / `release_milestones` on a sequential escrow before all earlier milestones are released |
| 29 | `DuplicateIndex` | `release_milestones` with a repeated index |
| 30 | `BelowReputationThreshold` | `issue_reputation` / `rate_client` when `released_amount < MIN_REPUTATION_VALUE` |
| 31 | `InvalidPanel` | `set_panel` — bad threshold/size or duplicate members |
| 32 | `PanelRequired` | `resolve_dispute` on an escrow with `total_amount >= PANEL_THRESHOLD_AMOUNT` (10^12) — settle via `vote_resolution` |
| 33 | `RoleUnchanged` | `grant_role` on an existing member / `revoke_role` on a non-member |
| 34 | `TooManyFunders` | `deposit_funds` / `deposit_from` by an 11th distinct funder |
| 35 | `FundingExpired` | deposit into a `Created` escrow after its funding deadline |
| 36 | `NotExpired` | `expire_unfunded` at or before the funding deadline; `resolve_expired_dispute` before the dispute timeout; `cancel_contract` before a funded escrow's cancellation notice expires or without a request |
| 36 | `NotExpired` | `expire_unfunded` at or before the funding deadline; `resolve_expired_dispute` before the dispute timeout; `reclaim_overdue` at or before the milestone due date |
| 37 | `ChangeOrderNotFound` | `accept_change_order` / `reject_change_order` without a pending proposal |
| 38 | `InvalidMetadata` | `set_terms` — milestone hash count is neither 0 nor the milestone count; `set_milestone_due` — date count is neither 0 nor the milestone count or dates are not strictly increasing; `reclaim_overdue` — milestone has no due date |
| 39 | `NoPendingUpgrade` | `cancel_upgrade` / `execute_upgrade` with nothing scheduled |
| 40 | `UpgradeNotReady` | `execute_upgrade` before the scheduled `eta` |
| 41 | `InvalidReviewWindow` | `create_contract_with_review` outside 1 hour..30 days |
| 42 | `MilestoneNotSubmitted` | `claim_milestone` on a milestone that was not submitted |
| 43 | `ReviewWindowActive` | `claim_milestone` before the review window elapsed |
| 44 | `TransferAmountMismatch` | any token transfer into/out of the contract that does not move the contract balance by exactly the requested amount (fee-on-transfer, rebasing or no-op tokens are rejected) |
| 45 | `InvalidAdmin` | `propose_admin` with the current admin |
| 46 | `NoPendingAdmin` | `accept_admin` / `cancel_admin_proposal` without a nomination |
| 47 | `EmergencyExitNotAvailable` | `emergency_withdraw` while unpaused or before the pause delay elapsed |
| 48 | `SettlementMismatch` | `accept_settlement` self-accept, without a proposal, with a different amount, or after `SETTLEMENT_VALID_SECS`; `accept_amendment` without a pending amendment or with a stale nonce; `accept_stream_extension` without a pending proposal |
| 49 | `FeeTooHigh` | `set_fee` above `MAX_FEE_BPS` |
| 50 | `InvalidSchedule` | `create_stream` with `start >= end` or a duration under 1 hour; `propose_stream_extension` / `accept_stream_extension` when `new_end <= max(end, now)` or `new_end - now < 1 hour` |
| 50 | `InvalidSchedule` | `create_stream` with `start >= end` or a duration under 1 hour; `create_stream_with_cliff` also requires `start <= cliff < end` |

Constants: `MIN_MILESTONE_AMOUNT = 1_000_000` (0.1 token at 7 decimals), `MIN_REPUTATION_VALUE = 10_000_000` (1 token at 7 decimals; ratings are weighted by the released amount and dust jobs cannot be rated — sybil resistance comes from this value threshold, not counterparty graph analysis, so clients who are also freelancers of the same counterparty are not blocked), `MAX_ESCROW_TOTAL = 10^18` stroops, `MAX_MILESTONES = 20`, `DISPUTE_TIMEOUT_SECS = 2_592_000` (30 days before anyone may settle a stalled dispute 50/50 through `resolve_expired_dispute`).
Constants: `MIN_MILESTONE_AMOUNT = 1_000_000` (0.1 token at 7 decimals), `MIN_REPUTATION_VALUE = 10_000_000` (1 token at 7 decimals; ratings are weighted by the released amount and dust jobs cannot be rated in either direction — sybil resistance comes from this value threshold, not counterparty graph analysis, so clients who are also freelancers of the same counterparty are not blocked), `MAX_ESCROW_TOTAL = 10^18` stroops, `MAX_MILESTONES = 20`.

Error codes are **append-only** and never renumbered — the frontend and backend map directly on them. The Soroban contract spec allows at most 50 error cases, which `EscrowError` has reached; newer failure modes reuse the closest existing code (e.g. amendments use `MilestoneAlreadyReleased` and `SettlementMismatch`).

## Build and test

```bash
rustup target add wasm32v1-none      # Rust 1.91 pinned in rust-toolchain.toml
cargo build --target wasm32v1-none --release
cargo test
```

The wasm is written to `target/wasm32v1-none/release/escrow.wasm`.

## Deploy

```bash
stellar contract deploy --wasm target/wasm32v1-none/release/escrow.wasm \
  --source <key> --network testnet \
  -- --admin <ADMIN_ADDRESS>
```

## License

MIT
