# Escrow ABI reference

This reference lists the public functions in the `#[contractimpl] impl Escrow` block of [lib.rs](../../contracts/escrow/src/lib.rs). Signatures match that block. The coverage test in `contracts/escrow/src/test.rs` keeps the section names in sync.

Signer, pause, error, and event notes describe checks and emissions visible in each entrypoint body; errors or events may also propagate through called helpers.

### propose_party_change

- Signature: `pub fn propose_party_change( env: Env, id: u64, current: Address, new_address: Address, ) -> Result<(), EscrowError>`
- Required signer: `current` (`require_auth`)
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `Unauthorized`; called helpers may propagate additional variants.
- Events: `party_p` topic

### accept_party_change

- Signature: `pub fn accept_party_change(env: Env, id: u64) -> Result<(), EscrowError>`
- Required signer: `pending.new_address` (`require_auth`)
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `ArithmeticOverflow`, `ChangeOrderNotFound`; called helpers may propagate additional variants.
- Events: `party_a` topic

### cancel_party_change

- Signature: `pub fn cancel_party_change(env: Env, id: u64, current: Address) -> Result<(), EscrowError>`
- Required signer: `current` (`require_auth`)
- Pause category: PAUSE_CREATE
- Errors: Referenced variants: `ChangeOrderNotFound`, `InvalidStatus`, `Unauthorized`; called helpers may propagate additional variants.
- Events: `party_c` topic

### get_pending_party_change

- Signature: `pub fn get_pending_party_change(env: Env, id: u64) -> Option<PartyChange>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### __constructor

- Signature: `pub fn __constructor(env: Env, admin: Address)`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: events::init

### initialize

- Signature: `pub fn initialize(env: Env, admin: Address) -> Result<(), EscrowError>`
- Required signer: `admin` (`require_auth`)
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `AlreadyInitialized`; called helpers may propagate additional variants.
- Events: events::init

### version

- Signature: `pub fn version(env: Env) -> u32`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `NotInitialized`; called helpers may propagate additional variants.
- Events: No direct event emission found; called helpers may emit events.

### get_admin

- Signature: `pub fn get_admin(env: Env) -> Result<Address, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: No direct event emission found; called helpers may emit events.

### propose_admin

- Signature: `pub fn propose_admin(env: Env, new_admin: Address) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `InvalidAdmin`; called helpers may propagate additional variants.
- Events: events::admin_proposed, events::emit_admin, `adm_prop` topic

### accept_admin

- Signature: `pub fn accept_admin(env: Env) -> Result<(), EscrowError>`
- Required signer: `pending` (`require_auth`)
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `NoPendingAdmin`; called helpers may propagate additional variants.
- Events: events::admin_accepted, events::emit_admin, `adm_acc` topic

### cancel_admin_proposal

- Signature: `pub fn cancel_admin_proposal(env: Env) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `NoPendingAdmin`; called helpers may propagate additional variants.
- Events: events::admin_cancelled, events::emit_admin, `adm_cncl` topic

### get_pending_admin

- Signature: `pub fn get_pending_admin(env: Env) -> Option<Address>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### set_paused

- Signature: `pub fn set_paused(env: Env, caller: Address, paused: bool) -> Result<(), EscrowError>`
- Required signer: `caller` (`require_auth`)
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `Unauthorized`; called helpers may propagate additional variants.
- Events: events::paused

### set_pause_flags

- Signature: `pub fn set_pause_flags(env: Env, caller: Address, flags: u32) -> Result<(), EscrowError>`
- Required signer: `caller` (`require_auth`)
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `InvalidAmount`, `Unauthorized`; called helpers may propagate additional variants.
- Events: events::emit_admin, events::pause_flags, `pause` topic

### set_fee

- Signature: `pub fn set_fee(env: Env, fee_bps: u32, treasury: Address) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `FeeTooHigh`, `InvalidParties`, `UpgradeNotReady`; called helpers may propagate additional variants.
- Events: events::emit_admin, events::fee_set, `fee_set` topic

### schedule_fee_change

- Signature: `pub fn schedule_fee_change( env: Env, fee_bps: u32, treasury: Address, ) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `ArithmeticOverflow`, `FeeTooHigh`, `InvalidParties`; called helpers may propagate additional variants.
- Events: events::emit_admin, events::fee_scheduled, `fee_sched` topic

### cancel_fee_change

- Signature: `pub fn cancel_fee_change(env: Env) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `NoPendingUpgrade`; called helpers may propagate additional variants.
- Events: events::emit_admin, events::fee_cancelled, `fee_cncl` topic

### execute_fee_change

- Signature: `pub fn execute_fee_change(env: Env) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `NoPendingUpgrade`, `UpgradeNotReady`; called helpers may propagate additional variants.
- Events: events::emit_admin, events::fee_executed, `fee_exec` topic

### get_pending_fee_change

- Signature: `pub fn get_pending_fee_change(env: Env) -> Option<PendingFeeChange>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_fee_config

- Signature: `pub fn get_fee_config(env: Env) -> (u32, Option<Address>)`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_escrow_fee

- Signature: `pub fn get_escrow_fee(env: Env, id: u64) -> u32`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_pause_flags

- Signature: `pub fn get_pause_flags(env: Env) -> u32`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_paused_at

- Signature: `pub fn get_paused_at(env: Env) -> Option<u64>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### emergency_withdraw

- Signature: `pub fn emergency_withdraw(env: Env, id: u64, caller: Address) -> Result<(), EscrowError>`
- Required signer: `caller` (`require_auth`)
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `ArithmeticOverflow`, `EmergencyExitNotAvailable`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::emit_escrow, `emerg` topic

### get_emergency_exit_eta

- Signature: `pub fn get_emergency_exit_eta(env: Env) -> Option<u64>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### is_paused

- Signature: `pub fn is_paused(env: Env) -> bool`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_liability

- Signature: `pub fn get_liability(env: Env, token: Address) -> i128`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_claimable

- Signature: `pub fn get_claimable(env: Env, recipient: Address, token: Address) -> i128`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### claim_funds

- Signature: `pub fn claim_funds(env: Env, recipient: Address, token: Address) -> Result<i128, EscrowError>`
- Required signer: `recipient` (`require_auth`)
- Pause category: PAUSE_RELEASE
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: No direct event emission found; called helpers may emit events.

### sweep_surplus

- Signature: `pub fn sweep_surplus(env: Env, token: Address, to: Address) -> Result<i128, EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `InvalidParties`, `NoSurplus`; called helpers may propagate additional variants.
- Events: events::emit_pair, events::sweep, `sweep` topic

### set_payout_address

- Signature: `pub fn set_payout_address(env: Env, id: u64, payout: Address) -> Result<(), EscrowError>`
- Required signer: `c.freelancer` (`require_auth`)
- Pause category: PAUSE_RELEASE
- Errors: Referenced variants: `InvalidParties`, `InvalidSplitConfig`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::emit_escrow, events::payout, `payout` topic

### get_payout_address

- Signature: `pub fn get_payout_address(env: Env, id: u64) -> Result<Address, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: No direct event emission found; called helpers may emit events.

### freeze_escrow

- Signature: `pub fn freeze_escrow(env: Env, id: u64, reason: Symbol) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `ContractNotFound`, `EscrowCompacted`, `EscrowFrozen`; called helpers may propagate additional variants.
- Events: events::emit_escrow, events::frozen, `frozen` topic

### unfreeze_escrow

- Signature: `pub fn unfreeze_escrow(env: Env, id: u64) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `ContractNotFound`, `EscrowCompacted`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::emit_escrow, events::unfrozen, `unfrozen` topic

### is_frozen

- Signature: `pub fn is_frozen(env: Env, id: u64) -> bool`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### set_max_open_escrows

- Signature: `pub fn set_max_open_escrows(env: Env, max: u32) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: events::emit_admin, events::max_open_escrows, `max_open` topic

### get_open_escrows

- Signature: `pub fn get_open_escrows(env: Env, client: Address) -> u32`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### recount_open_escrows

- Signature: `pub fn recount_open_escrows(env: Env, client: Address, start: u32, limit: u32) -> u32`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: `recount` topic

### set_token_allowed

- Signature: `pub fn set_token_allowed(env: Env, token: Address, allowed: bool) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `InvalidParties`; called helpers may propagate additional variants.
- Events: events::emit_admin, events::token_allowed, `tok_allow` topic

### is_token_allowed

- Signature: `pub fn is_token_allowed(env: Env, token: Address) -> bool`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### set_allowlist_enabled

- Signature: `pub fn set_allowlist_enabled(env: Env, enabled: bool) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: events::allowlist_enabled, events::emit_admin, `allowlist` topic

### is_allowlist_enabled

- Signature: `pub fn is_allowlist_enabled(env: Env) -> bool`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### create_contract

- Signature: `pub fn create_contract( env: Env, client: Address, freelancer: Address, token: Address, milestone_amounts: Vec<i128>, ) -> Result<u64, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: No direct event emission found; called helpers may emit events.

### create_contract_with_review

- Signature: `pub fn create_contract_with_review( env: Env, client: Address, freelancer: Address, token: Address, milestone_amounts: Vec<i128>, review_window_secs: u64, ) -> Result<u64, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `InvalidReviewWindow`; called helpers may propagate additional variants.
- Events: No direct event emission found; called helpers may emit events.

### create_and_fund

- Signature: `pub fn create_and_fund( env: Env, client: Address, freelancer: Address, token: Address, milestone_amounts: Vec<i128>, ) -> Result<u64, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: No direct event emission found; called helpers may emit events.

### accept_escrow

- Signature: `pub fn accept_escrow(env: Env, id: u64) -> Result<(), EscrowError>`
- Required signer: `c.freelancer` (`require_auth`)
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::accepted

### is_accepted

- Signature: `pub fn is_accepted(env: Env, id: u64) -> bool`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### create_contract_sequential

- Signature: `pub fn create_contract_sequential( env: Env, client: Address, freelancer: Address, token: Address, milestone_amounts: Vec<i128>, ) -> Result<u64, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: events::emit_escrow, events::sequential, `seq` topic

### next_releasable

- Signature: `pub fn next_releasable(env: Env, id: u64) -> Result<Option<u32>, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: No direct event emission found; called helpers may emit events.

### set_team_split

- Signature: `pub fn set_team_split( env: Env, id: u64, payees: Vec<(Address, u32)>, ) -> Result<(), EscrowError>`
- Required signer: `c.freelancer` (`require_auth`)
- Pause category: PAUSE_CREATE
- Errors: Referenced variants: `InvalidSplitConfig`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::emit_escrow, events::team, `team` topic

### get_team_split

- Signature: `pub fn get_team_split(env: Env, id: u64) -> Vec<(Address, u32)>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### deposit_funds

- Signature: `pub fn deposit_funds(env: Env, id: u64, amount: i128) -> Result<(), EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: PAUSE_DEPOSIT
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: No direct event emission found; called helpers may emit events.

### deposit_from

- Signature: `pub fn deposit_from(env: Env, id: u64, funder: Address, amount: i128) -> Result<(), EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: PAUSE_DEPOSIT
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: No direct event emission found; called helpers may emit events.

### withdraw_deposit

- Signature: `pub fn withdraw_deposit( env: Env, id: u64, funder: Address, amount: i128, ) -> Result<(), EscrowError>`
- Required signer: `funder` (`require_auth`)
- Pause category: PAUSE_DEPOSIT
- Errors: Referenced variants: `ArithmeticOverflow`, `InsufficientFunds`, `InvalidAmount`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::emit_escrow, `wd_dep` topic

### get_funders

- Signature: `pub fn get_funders(env: Env, id: u64) -> Map<Address, i128>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### submit_milestone

- Signature: `pub fn submit_milestone(env: Env, id: u64, index: u32) -> Result<(), EscrowError>`
- Required signer: `c.freelancer` (`require_auth`)
- Pause category: PAUSE_RELEASE
- Errors: Referenced variants: `ArithmeticOverflow`, `InsufficientFunds`, `InvalidStatus`, `MilestoneAlreadyReleased`; called helpers may propagate additional variants.
- Events: events::submit

### claim_milestone

- Signature: `pub fn claim_milestone(env: Env, id: u64, index: u32) -> Result<(), EscrowError>`
- Required signer: `c.freelancer` (`require_auth`)
- Pause category: PAUSE_RELEASE
- Errors: Referenced variants: `ArithmeticOverflow`, `InsufficientFunds`, `InvalidStatus`, `MilestoneNotSubmitted`, `ReviewWindowActive`; called helpers may propagate additional variants.
- Events: events::claim, events::completed, events::release

### get_milestone_status

- Signature: `pub fn get_milestone_status(env: Env, id: u64, index: u32) -> Result<MilestoneStatus, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `MilestoneNotFound`; called helpers may propagate additional variants.
- Events: No direct event emission found; called helpers may emit events.

### get_submitted_at

- Signature: `pub fn get_submitted_at(env: Env, id: u64, index: u32) -> Option<u64>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_review_window

- Signature: `pub fn get_review_window(env: Env, id: u64) -> Result<u64, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: No direct event emission found; called helpers may emit events.

### release_milestone

- Signature: `pub fn release_milestone(env: Env, id: u64, index: u32) -> Result<(), EscrowError>`
- Required signer: `c.client` (`require_auth`)
- Pause category: PAUSE_RELEASE
- Errors: Referenced variants: `InvalidStatus`, `Unauthorized`; called helpers may propagate additional variants.
- Events: No direct event emission found; called helpers may emit events.

### set_approvers

- Signature: `pub fn set_approvers( env: Env, id: u64, approvers: Vec<Address>, threshold: u32, ) -> Result<(), EscrowError>`
- Required signer: `c.client` (`require_auth`)
- Pause category: PAUSE_CREATE
- Errors: Referenced variants: `InvalidPanel`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::approvers_set

### approve_release

- Signature: `pub fn approve_release( env: Env, id: u64, index: u32, approver: Address, ) -> Result<(), EscrowError>`
- Required signer: `approver` (`require_auth`)
- Pause category: PAUSE_RELEASE
- Errors: Referenced variants: `InvalidStatus`, `Unauthorized`; called helpers may propagate additional variants.
- Events: events::approval

### get_approvers

- Signature: `pub fn get_approvers(env: Env, id: u64) -> Vec<Address>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_approval_threshold

- Signature: `pub fn get_approval_threshold(env: Env, id: u64) -> u32`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_approvals

- Signature: `pub fn get_approvals(env: Env, id: u64, index: u32) -> Vec<Address>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### release_partial

- Signature: `pub fn release_partial(env: Env, id: u64, index: u32, amount: i128) -> Result<(), EscrowError>`
- Required signer: `c.client` (`require_auth`)
- Pause category: PAUSE_RELEASE
- Errors: Referenced variants: `ArithmeticOverflow`, `InsufficientFunds`, `InvalidAmount`, `InvalidStatus`, `Unauthorized`; called helpers may propagate additional variants.
- Events: events::completed, events::partial_release

### get_milestone_paid

- Signature: `pub fn get_milestone_paid(env: Env, id: u64, index: u32) -> Result<i128, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `MilestoneNotFound`; called helpers may propagate additional variants.
- Events: No direct event emission found; called helpers may emit events.

### release_milestones

- Signature: `pub fn release_milestones(env: Env, id: u64, indices: Vec<u32>) -> Result<i128, EscrowError>`
- Required signer: `c.client` (`require_auth`)
- Pause category: PAUSE_RELEASE
- Errors: Referenced variants: `ArithmeticOverflow`, `DuplicateIndex`, `InsufficientFunds`, `InvalidMilestones`, `InvalidStatus`, `MilestoneNotFound`, `OutOfOrder`, `Unauthorized`; called helpers may propagate additional variants.
- Events: events::batch_release, events::completed, events::release

### pay_bonus

- Signature: `pub fn pay_bonus(env: Env, id: u64, amount: i128) -> Result<(), EscrowError>`
- Required signer: `c.client` (`require_auth`)
- Pause category: PAUSE_RELEASE
- Errors: Referenced variants: `ArithmeticOverflow`, `InvalidAmount`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::bonus

### get_bonus

- Signature: `pub fn get_bonus(env: Env, id: u64) -> i128`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_bonus_total

- Signature: `pub fn get_bonus_total(env: Env, freelancer: Address) -> i128`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### open_dispute

- Signature: `pub fn open_dispute(env: Env, id: u64, caller: Address) -> Result<(), EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: PAUSE_DISPUTE
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: No direct event emission found; called helpers may emit events.

### open_dispute_with_reason

- Signature: `pub fn open_dispute_with_reason( env: Env, id: u64, caller: Address, reason: Symbol, ) -> Result<(), EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: No direct event emission found; called helpers may emit events.

### propose_arbiter

- Signature: `pub fn propose_arbiter(env: Env, id: u64, arbiter: Address) -> Result<(), EscrowError>`
- Required signer: `c.client` (`require_auth`)
- Pause category: PAUSE_CREATE
- Errors: Referenced variants: `InvalidParties`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: `arb_prop` topic

### accept_arbiter

- Signature: `pub fn accept_arbiter(env: Env, id: u64) -> Result<(), EscrowError>`
- Required signer: `c.freelancer` (`require_auth`)
- Pause category: PAUSE_CREATE
- Errors: Referenced variants: `ChangeOrderNotFound`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: `arb_set` topic

### get_arbiter

- Signature: `pub fn get_arbiter(env: Env, id: u64) -> Option<Address>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### resolve_dispute

- Signature: `pub fn resolve_dispute( env: Env, caller: Address, id: u64, freelancer_bps: u32, bond_to_opener: bool, ) -> Result<(), EscrowError>`
- Required signer: `caller` (`require_auth`)
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `InvalidSplit`, `InvalidStatus`, `PanelRequired`, `Unauthorized`; called helpers may propagate additional variants.
- Events: No direct event emission found; called helpers may emit events.

### open_milestone_dispute

- Signature: `pub fn open_milestone_dispute( env: Env, id: u64, index: u32, caller: Address, ) -> Result<(), EscrowError>`
- Required signer: `caller` (`require_auth`)
- Pause category: PAUSE_DISPUTE
- Errors: Referenced variants: `ArithmeticOverflow`, `DuplicateIndex`, `InsufficientFunds`, `InvalidAmount`, `InvalidStatus`, `MilestoneAlreadyReleased`, `MilestoneNotFound`, `Unauthorized`; called helpers may propagate additional variants.
- Events: events::milestone_dispute

### resolve_milestone_dispute

- Signature: `pub fn resolve_milestone_dispute( env: Env, caller: Address, id: u64, index: u32, freelancer_bps: u32, bond_to_opener: bool, ) -> Result<(), EscrowError>`
- Required signer: `caller` (`require_auth`)
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `ArithmeticOverflow`, `InsufficientFunds`, `InvalidSplit`, `InvalidStatus`, `MilestoneAlreadyReleased`, `MilestoneNotFound`, `Unauthorized`; called helpers may propagate additional variants.
- Events: events::completed, events::milestone_resolved

### get_milestone_dispute

- Signature: `pub fn get_milestone_dispute(env: Env, id: u64, index: u32) -> Option<(Address, i128, i128)>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### set_panel

- Signature: `pub fn set_panel(env: Env, members: Vec<Address>, threshold: u32) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `UpgradeNotReady`; called helpers may propagate additional variants.
- Events: events::panel

### schedule_panel_change

- Signature: `pub fn schedule_panel_change( env: Env, members: Vec<Address>, threshold: u32, ) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `ArithmeticOverflow`; called helpers may propagate additional variants.
- Events: No direct event emission found; called helpers may emit events.

### cancel_panel_change

- Signature: `pub fn cancel_panel_change(env: Env) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `NoPendingUpgrade`; called helpers may propagate additional variants.
- Events: No direct event emission found; called helpers may emit events.

### execute_panel_change

- Signature: `pub fn execute_panel_change(env: Env) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `NoPendingUpgrade`, `UpgradeNotReady`; called helpers may propagate additional variants.
- Events: events::emit_admin, `panel` topic

### get_pending_panel_change

- Signature: `pub fn get_pending_panel_change(env: Env) -> Option<PendingPanelChange>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### vote_resolution

- Signature: `pub fn vote_resolution( env: Env, member: Address, id: u64, freelancer_bps: u32, ) -> Result<(), EscrowError>`
- Required signer: `member` (`require_auth`)
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `InvalidSplit`, `InvalidStatus`, `Unauthorized`; called helpers may propagate additional variants.
- Events: events::emit_escrow, events::panel_vote, events::panel_vote_tally, `vote` topic, `voted` topic

### resolve_expired_dispute

- Signature: `pub fn resolve_expired_dispute(env: Env, id: u64) -> Result<(), EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `ArithmeticOverflow`, `InvalidStatus`, `NotExpired`; called helpers may propagate additional variants.
- Events: events::dispute_timeout

### propose_change_order

- Signature: `pub fn propose_change_order(env: Env, id: u64, amounts: Vec<i128>) -> Result<(), EscrowError>`
- Required signer: `c.client` (`require_auth`)
- Pause category: PAUSE_CREATE
- Errors: Referenced variants: `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::emit_escrow, `chg_prop` topic

### propose_change_order_with_due

- Signature: `pub fn propose_change_order_with_due( env: Env, id: u64, amounts: Vec<i128>, due_dates: Vec<u64>, ) -> Result<(), EscrowError>`
- Required signer: `c.client` (`require_auth`)
- Pause category: PAUSE_CREATE
- Errors: Referenced variants: `InvalidAmount`, `InvalidMetadata`, `InvalidMilestones`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::change_order_proposed

### accept_change_order

- Signature: `pub fn accept_change_order(env: Env, id: u64) -> Result<(u32, i128), EscrowError>`
- Required signer: `c.freelancer` (`require_auth`)
- Pause category: PAUSE_CREATE
- Errors: Referenced variants: `ArithmeticOverflow`, `ChangeOrderNotFound`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::change_order_accepted, events::emit_escrow, `chg_ord` topic

### reject_change_order

- Signature: `pub fn reject_change_order(env: Env, id: u64) -> Result<(), EscrowError>`
- Required signer: `c.freelancer` (`require_auth`)
- Pause category: PAUSE_CREATE
- Errors: Referenced variants: `ChangeOrderNotFound`; called helpers may propagate additional variants.
- Events: events::change_order_rejected, events::emit_escrow, `chg_rej` topic

### get_change_order

- Signature: `pub fn get_change_order(env: Env, id: u64) -> Option<Vec<i128>>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### set_milestone_due

- Signature: `pub fn set_milestone_due(env: Env, id: u64, dates: Vec<u64>) -> Result<(), EscrowError>`
- Required signer: `c.client` (`require_auth`)
- Pause category: PAUSE_CREATE
- Errors: Referenced variants: `InvalidMetadata`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::emit_escrow, events::milestone_due, `m_due` topic

### accept_milestone_due

- Signature: `pub fn accept_milestone_due(env: Env, id: u64) -> Result<(), EscrowError>`
- Required signer: `c.freelancer` (`require_auth`)
- Pause category: PAUSE_CREATE
- Errors: Referenced variants: `InvalidMetadata`; called helpers may propagate additional variants.
- Events: `m_ack` topic

### get_milestone_due

- Signature: `pub fn get_milestone_due(env: Env, id: u64, index: u32) -> Option<u64>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### is_milestone_due_acked

- Signature: `pub fn is_milestone_due_acked(env: Env, id: u64) -> bool`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### reclaim_overdue

- Signature: `pub fn reclaim_overdue(env: Env, id: u64, index: u32) -> Result<(), EscrowError>`
- Required signer: `c.client` (`require_auth`)
- Pause category: PAUSE_CANCEL
- Errors: Referenced variants: `ArithmeticOverflow`, `InvalidMetadata`, `InvalidStatus`, `NotExpired`; called helpers may propagate additional variants.
- Events: events::emit_escrow, events::milestone_reclaimed, `reclaim` topic

### set_terms

- Signature: `pub fn set_terms( env: Env, id: u64, terms_hash: BytesN<32>, milestone_hashes: Vec<BytesN<32>>, ) -> Result<(), EscrowError>`
- Required signer: `c.client` (`require_auth`)
- Pause category: PAUSE_CREATE
- Errors: Referenced variants: `InvalidMetadata`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::terms

### deliver

- Signature: `pub fn deliver( env: Env, id: u64, index: u32, delivery_hash: BytesN<32>, ) -> Result<(), EscrowError>`
- Required signer: `c.freelancer` (`require_auth`)
- Pause category: PAUSE_RELEASE
- Errors: Referenced variants: `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::deliver

### get_terms

- Signature: `pub fn get_terms(env: Env, id: u64) -> Option<(BytesN<32>, Vec<BytesN<32>>)>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_delivery

- Signature: `pub fn get_delivery(env: Env, id: u64, index: u32) -> Option<BytesN<32>>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### expire_unfunded

- Signature: `pub fn expire_unfunded(env: Env, id: u64) -> Result<(), EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: PAUSE_CANCEL
- Errors: Referenced variants: `InvalidStatus`, `NotExpired`; called helpers may propagate additional variants.
- Events: events::emit_escrow, `expired` topic

### get_fund_by

- Signature: `pub fn get_fund_by(env: Env, id: u64) -> u64`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### propose_settlement

- Signature: `pub fn propose_settlement( env: Env, id: u64, proposer: Address, freelancer_amount: i128, ) -> Result<(), EscrowError>`
- Required signer: `proposer` (`require_auth`)
- Pause category: PAUSE_CANCEL
- Errors: Referenced variants: `ArithmeticOverflow`, `InvalidAmount`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::emit_escrow, `settle_p` topic

### accept_settlement

- Signature: `pub fn accept_settlement( env: Env, id: u64, acceptor: Address, freelancer_amount: i128, ) -> Result<(), EscrowError>`
- Required signer: `acceptor` (`require_auth`)
- Pause category: PAUSE_CANCEL
- Errors: Referenced variants: `ArithmeticOverflow`, `InvalidAmount`, `InvalidStatus`, `SettlementMismatch`; called helpers may propagate additional variants.
- Events: events::emit_escrow, events::publish_escrow_settled_v2, `settled` topic

### withdraw_settlement

- Signature: `pub fn withdraw_settlement(env: Env, id: u64, proposer: Address) -> Result<(), EscrowError>`
- Required signer: `proposer` (`require_auth`)
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `SettlementMismatch`, `Unauthorized`; called helpers may propagate additional variants.
- Events: events::emit_escrow, `settle_w` topic

### get_settlement

- Signature: `pub fn get_settlement(env: Env, id: u64) -> Option<SettlementProposal>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### resign

- Signature: `pub fn resign(env: Env, id: u64) -> Result<(), EscrowError>`
- Required signer: `c.freelancer` (`require_auth`)
- Pause category: PAUSE_CANCEL
- Errors: Referenced variants: `ArithmeticOverflow`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::emit_escrow, `resign` topic

### get_resignations

- Signature: `pub fn get_resignations(env: Env, freelancer: Address) -> u32`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### was_resigned

- Signature: `pub fn was_resigned(env: Env, id: u64) -> bool`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### request_cancel

- Signature: `pub fn request_cancel(env: Env, id: u64) -> Result<(), EscrowError>`
- Required signer: `c.client` (`require_auth`)
- Pause category: PAUSE_CANCEL
- Errors: Referenced variants: `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::cancel_requested

### withdraw_cancel_request

- Signature: `pub fn withdraw_cancel_request(env: Env, id: u64) -> Result<(), EscrowError>`
- Required signer: `c.client` (`require_auth`)
- Pause category: PAUSE_CANCEL
- Errors: Referenced variants: `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::cancel_request_withdrawn

### cancel_contract

- Signature: `pub fn cancel_contract(env: Env, id: u64) -> Result<(), EscrowError>`
- Required signer: `c.client` (`require_auth`)
- Pause category: PAUSE_CANCEL
- Errors: Referenced variants: `ArithmeticOverflow`, `InvalidStatus`, `NotExpired`; called helpers may propagate additional variants.
- Events: events::cancel

### issue_reputation

- Signature: `pub fn issue_reputation(env: Env, id: u64, rating: u32) -> Result<(), EscrowError>`
- Required signer: `c.client` (`require_auth`)
- Pause category: PAUSE_REPUTATION
- Errors: Referenced variants: `BelowReputationThreshold`, `EscrowCompacted`, `InvalidRating`, `InvalidStatus`, `ReputationAlreadyIssued`; called helpers may propagate additional variants.
- Events: events::reputation

### rate_client

- Signature: `pub fn rate_client(env: Env, id: u64, rating: u32) -> Result<(), EscrowError>`
- Required signer: `c.freelancer` (`require_auth`)
- Pause category: PAUSE_REPUTATION
- Errors: Referenced variants: `BelowReputationThreshold`, `InvalidRating`, `InvalidStatus`, `ReputationAlreadyIssued`; called helpers may propagate additional variants.
- Events: events::client_rating, events::emit_escrow, `rep_cli` topic

### void_rating

- Signature: `pub fn void_rating(env: Env, id: u64, reason: Symbol) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: PAUSE_REPUTATION
- Errors: Referenced variants: `RatingAlreadyVoided`, `RatingNotFound`; called helpers may propagate additional variants.
- Events: events::emit_escrow, events::rating_voided, `rep_void` topic

### get_rating

- Signature: `pub fn get_rating(env: Env, id: u64) -> Option<RatingRecord>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### void_client_rating

- Signature: `pub fn void_client_rating(env: Env, id: u64, reason: Symbol) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: PAUSE_REPUTATION
- Errors: Referenced variants: `RatingAlreadyVoided`, `RatingNotFound`; called helpers may propagate additional variants.
- Events: `rep_cvoid` topic

### get_client_rating

- Signature: `pub fn get_client_rating(env: Env, id: u64) -> Option<ClientRatingRecord>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_contract

- Signature: `pub fn get_contract(env: Env, id: u64) -> Result<EscrowContract, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: No direct event emission found; called helpers may emit events.

### migrate_escrows

- Signature: `pub fn migrate_escrows(env: Env, ids: Vec<u64>) -> Result<u32, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `InvalidAmount`; called helpers may propagate additional variants.
- Events: events::emit_admin, events::migrated, `migrated` topic

### extend_escrow_ttl

- Signature: `pub fn extend_escrow_ttl(env: Env, id: u64) -> Result<(), EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `ContractNotFound`; called helpers may propagate additional variants.
- Events: No direct event emission found; called helpers may emit events.

### extend_escrows_ttl

- Signature: `pub fn extend_escrows_ttl(env: Env, ids: Vec<u64>) -> Result<u32, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `InvalidAmount`; called helpers may propagate additional variants.
- Events: No direct event emission found; called helpers may emit events.

### extend_reputation_ttl

- Signature: `pub fn extend_reputation_ttl(env: Env, freelancer: Address)`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### extend_party_ttl

- Signature: `pub fn extend_party_ttl(env: Env, party: Address, start_page: u32, max_pages: u32)`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### count_client_escrows

- Signature: `pub fn count_client_escrows(env: Env, client: Address) -> u32`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### count_freelancer_escrows

- Signature: `pub fn count_freelancer_escrows(env: Env, freelancer: Address) -> u32`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_client_escrows

- Signature: `pub fn get_client_escrows(env: Env, client: Address, start: u32, limit: u32) -> Vec<u64>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_freelancer_escrows

- Signature: `pub fn get_freelancer_escrows( env: Env, freelancer: Address, start: u32, limit: u32, ) -> Vec<u64>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### create_stream

- Signature: `pub fn create_stream( env: Env, client: Address, freelancer: Address, token: Address, amount: i128, start: u64, end: u64, ) -> Result<u64, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `InvalidSchedule`; called helpers may propagate additional variants.
- Events: No direct event emission found; called helpers may emit events.

### create_stream_with_cliff

- Signature: `pub fn create_stream_with_cliff( env: Env, client: Address, freelancer: Address, token: Address, amount: i128, start: u64, cliff: u64, end: u64, ) -> Result<u64, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `InvalidSchedule`; called helpers may propagate additional variants.
- Events: No direct event emission found; called helpers may emit events.

### vested

- Signature: `pub fn vested(env: Env, id: u64) -> Result<i128, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `ContractNotFound`; called helpers may propagate additional variants.
- Events: No direct event emission found; called helpers may emit events.

### get_stream

- Signature: `pub fn get_stream(env: Env, id: u64) -> Result<Stream, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `ContractNotFound`; called helpers may propagate additional variants.
- Events: No direct event emission found; called helpers may emit events.

### propose_stream_extension

- Signature: `pub fn propose_stream_extension( env: Env, id: u64, proposer: Address, new_amount: i128, new_end: u64, ) -> Result<(), EscrowError>`
- Required signer: `proposer` (`require_auth`)
- Pause category: PAUSE_CREATE
- Errors: Referenced variants: `ContractNotFound`, `InvalidStatus`, `Unauthorized`; called helpers may propagate additional variants.
- Events: `strm_extp` topic

### accept_stream_extension

- Signature: `pub fn accept_stream_extension( env: Env, id: u64, acceptor: Address, ) -> Result<(), EscrowError>`
- Required signer: `acceptor` (`require_auth`)
- Pause category: PAUSE_CREATE
- Errors: Referenced variants: `ArithmeticOverflow`, `ContractNotFound`, `InvalidStatus`, `SettlementMismatch`, `Unauthorized`; called helpers may propagate additional variants.
- Events: `strm_ext` topic

### get_stream_extension

- Signature: `pub fn get_stream_extension(env: Env, id: u64) -> Option<StreamExtension>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### withdraw_vested

- Signature: `pub fn withdraw_vested(env: Env, id: u64) -> Result<i128, EscrowError>`
- Required signer: `c.freelancer` (`require_auth`)
- Pause category: PAUSE_RELEASE
- Errors: Referenced variants: `ArithmeticOverflow`, `ContractNotFound`, `InvalidAmount`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::completed, events::emit_escrow, `stream_wd` topic

### stop_stream

- Signature: `pub fn stop_stream(env: Env, id: u64) -> Result<(), EscrowError>`
- Required signer: `c.client` (`require_auth`)
- Pause category: PAUSE_CANCEL
- Errors: Referenced variants: `ArithmeticOverflow`, `ContractNotFound`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::emit_escrow, `stream_st` topic

### propose_amendment

- Signature: `pub fn propose_amendment( env: Env, id: u64, proposer: Address, new_amounts: Vec<i128>, ) -> Result<u32, EscrowError>`
- Required signer: `proposer` (`require_auth`)
- Pause category: PAUSE_CREATE
- Errors: Referenced variants: `ArithmeticOverflow`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::emit_escrow, `amend_p` topic

### accept_amendment

- Signature: `pub fn accept_amendment(env: Env, id: u64, acceptor: Address, nonce: u32) -> Result<(), EscrowError>`
- Required signer: `acceptor` (`require_auth`)
- Pause category: PAUSE_CREATE
- Errors: Referenced variants: `ArithmeticOverflow`, `InvalidStatus`, `SettlementMismatch`, `Unauthorized`; called helpers may propagate additional variants.
- Events: events::emit_escrow, `amended` topic

### get_amendment

- Signature: `pub fn get_amendment(env: Env, id: u64) -> Option<Amendment>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_milestone

- Signature: `pub fn get_milestone(env: Env, id: u64, index: u32) -> Result<Milestone, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `MilestoneNotFound`; called helpers may propagate additional variants.
- Events: No direct event emission found; called helpers may emit events.

### get_escrow_summary

- Signature: `pub fn get_escrow_summary(env: Env, id: u64) -> Result<EscrowSummary, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: No direct event emission found; called helpers may emit events.

### get_escrow_summaries

- Signature: `pub fn get_escrow_summaries( env: Env, ids: Vec<u64>, ) -> Result<Vec<EscrowSummary>, EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `InvalidAmount`; called helpers may propagate additional variants.
- Events: No direct event emission found; called helpers may emit events.

### compact_escrow

- Signature: `pub fn compact_escrow(env: Env, id: u64) -> Result<(), EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `ArithmeticOverflow`, `NotCompactable`; called helpers may propagate additional variants.
- Events: events::compacted, events::emit_escrow, `compact` topic

### get_receipt

- Signature: `pub fn get_receipt(env: Env, id: u64) -> Option<EscrowReceipt>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### contract_count

- Signature: `pub fn contract_count(env: Env) -> u64`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_reputation

- Signature: `pub fn get_reputation(env: Env, freelancer: Address) -> Reputation`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_weighted_reputation

- Signature: `pub fn get_weighted_reputation(env: Env, freelancer: Address) -> WeightedReputation`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_reputation_score

- Signature: `pub fn get_reputation_score(env: Env, freelancer: Address) -> Option<u32>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### grant_role

- Signature: `pub fn grant_role(env: Env, role: Role, account: Address) -> Result<(), EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: No direct event emission found; called helpers may emit events.

### revoke_role

- Signature: `pub fn revoke_role(env: Env, role: Role, account: Address) -> Result<(), EscrowError>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Returns `EscrowError`; variants may propagate from called helpers.
- Events: No direct event emission found; called helpers may emit events.

### has_role

- Signature: `pub fn has_role(env: Env, role: Role, account: Address) -> bool`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### schedule_upgrade

- Signature: `pub fn schedule_upgrade(env: Env, wasm_hash: BytesN<32>) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `ArithmeticOverflow`, `InvalidMetadata`; called helpers may propagate additional variants.
- Events: events::emit_admin, events::upgrade_scheduled, `upg_sched` topic

### cancel_upgrade

- Signature: `pub fn cancel_upgrade(env: Env) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `NoPendingUpgrade`; called helpers may propagate additional variants.
- Events: events::emit_admin, events::upgrade_cancelled, `upg_cncl` topic

### execute_upgrade

- Signature: `pub fn execute_upgrade(env: Env) -> Result<(), EscrowError>`
- Required signer: admin via `require_admin`
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: Referenced variants: `ArithmeticOverflow`, `NoPendingUpgrade`, `UpgradeNotReady`; called helpers may propagate additional variants.
- Events: events::emit_admin, events::upgraded, `upgraded` topic

### get_pending_upgrade

- Signature: `pub fn get_pending_upgrade(env: Env) -> Option<PendingUpgrade>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_panel

- Signature: `pub fn get_panel(env: Env) -> Option<Panel>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_votes

- Signature: `pub fn get_votes(env: Env, id: u64) -> Map<Address, u32>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### submit_evidence

- Signature: `pub fn submit_evidence( env: Env, id: u64, caller: Address, evidence_hash: BytesN<32>, ) -> Result<(), EscrowError>`
- Required signer: `caller` (`require_auth`)
- Pause category: PAUSE_DISPUTE
- Errors: Referenced variants: `InvalidAmount`, `InvalidStatus`; called helpers may propagate additional variants.
- Events: events::evidence

### get_evidence

- Signature: `pub fn get_evidence(env: Env, id: u64) -> Vec<(Address, BytesN<32>, u64)>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_dispute_bond

- Signature: `pub fn get_dispute_bond(env: Env, id: u64) -> Option<(Address, i128)>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_dispute_reason

- Signature: `pub fn get_dispute_reason(env: Env, id: u64) -> Option<Symbol>`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_client_reputation

- Signature: `pub fn get_client_reputation(env: Env, client: Address) -> Reputation`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.

### get_outcomes

- Signature: `pub fn get_outcomes(env: Env, addr: Address) -> Outcomes`
- Required signer: No direct signer check found; called helpers may enforce authorization.
- Pause category: No direct pause category found; called helpers may enforce one.
- Errors: No `EscrowError` return in signature.
- Events: No direct event emission found; called helpers may emit events.
