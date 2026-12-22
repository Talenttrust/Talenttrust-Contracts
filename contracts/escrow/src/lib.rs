//! TalentTrust escrow contract for milestone-based freelancer payments on Stellar (Soroban).
//!
//! Lifecycle:
//! 1. `initialize(admin)` once after deployment.
//! 2. A client calls `create_contract(client, freelancer, token, milestone_amounts)`.
//! 3. The client funds the escrow with `deposit_funds` (real token transfer into the contract).
//! 4. The client approves work with `release_milestone`, paying the freelancer per milestone.
//! 5. Either party may `open_dispute`; the admin settles with `resolve_dispute`.
//!    A single contested deliverable can instead be locked with
//!    `open_milestone_dispute` and settled with `resolve_milestone_dispute`,
//!    leaving the other milestones fully operational.
//! 6. The client can `cancel_contract` before completion to recover unreleased funds.
//! 7. After completion the client may `issue_reputation` for the freelancer.
//! 8. The client may `pay_bonus` directly to the freelancer (tip/bonus).
//! 9. After completion or resolution the freelancer may `rate_client` to rate the client.
//! 10. Anyone may `expire_unfunded` an escrow still unfunded past its funding deadline,
//!     refunding any partial deposit to its funders.
//!
//! Storage versioning: escrows are stored under `DataKey::ContractV(id)` as a
//! `StoredEscrow` envelope. Entries written under the legacy `DataKey::Contract(id)`
//! key are read transparently and migrated lazily by the first mutation (or eagerly
//! via the permissionless `migrate_escrows`). Reads never write.
#![no_std]

use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, symbol_short, token, Address, BytesN, Env, Map, Symbol,
    Vec,
};

/// How long a `Disputed` escrow may stay unresolved before anyone can settle it
/// through `resolve_expired_dispute` (30 days).
pub const DISPUTE_TIMEOUT_SECS: u64 = 2_592_000;
/// Freelancer share applied by `resolve_expired_dispute`: 5,000 bps (50%) of
/// the held balance, with the rounding remainder going to the client.
pub const DISPUTE_TIMEOUT_SPLIT_BPS: u32 = 5_000;
pub const MAX_MILESTONES: u32 = 20;
/// Maximum number of ids accepted by `get_escrow_summaries`.
pub const MAX_SUMMARY_BATCH: u32 = 25;
/// Maximum number of escrow ids accepted by a single `migrate_escrows` call.
pub const MAX_MIGRATE_BATCH: u32 = 50;
/// Maximum number of escrow ids stored in a single per-party index entry and
/// the maximum page size returned by the paginated index read APIs.
pub const ESCROW_INDEX_PAGE_SIZE: u32 = 50;
/// Maximum number of index pages `extend_party_ttl` extends per call.
pub const MAX_PARTY_TTL_PAGES: u32 = 10;
pub const BPS_DENOMINATOR: i128 = 10_000;
/// 48-hour time-lock delay before a scheduled WASM upgrade can be executed.
pub const UPGRADE_DELAY_SECS: u64 = 172_800;
/// 48-hour time-lock delay before a scheduled governance parameter change
/// (e.g. protocol fee increase or arbiter panel replacement) can be executed.
pub const PARAM_DELAY_SECS: u64 = 172_800;
/// Pause categories (bitmask) for `set_pause_flags`.
pub const PAUSE_CREATE: u32 = 1;
pub const PAUSE_DEPOSIT: u32 = 2;
pub const PAUSE_RELEASE: u32 = 4;
pub const PAUSE_DISPUTE: u32 = 8;
pub const PAUSE_CANCEL: u32 = 16;
pub const PAUSE_REPUTATION: u32 = 32;
pub const PAUSE_ALL: u32 = 63;
/// Maximum protocol fee: 500 bps (5%).
pub const MAX_FEE_BPS: u32 = 500;
/// Minimum continuous pause before either party can force an emergency exit (30 days).
pub const EMERGENCY_EXIT_DELAY_SECS: u64 = 30 * 86_400;
/// Minimum review window after a milestone submission: 1 hour.
pub const MIN_REVIEW_WINDOW_SECS: u64 = 3_600;
/// Maximum review window after a milestone submission: 30 days.
pub const MAX_REVIEW_WINDOW_SECS: u64 = 30 * 86_400;
/// Review window used by `create_contract` / `create_contract_sequential` /
/// `create_and_fund` (7 days); `create_contract_with_review` sets a custom one.
pub const DEFAULT_REVIEW_WINDOW_SECS: u64 = 7 * 86_400;
/// Funding window after creation (14 days); afterwards an escrow still in
/// `Created` can no longer be funded and may be expired by anyone.
pub const FUNDING_WINDOW_SECS: u64 = 14 * 86_400;
/// Validity window for a mutual settlement proposal (7 days); after
/// `created_at + SETTLEMENT_VALID_SECS`, `accept_settlement` returns
/// `SettlementMismatch`.
pub const SETTLEMENT_VALID_SECS: u64 = 7 * 86_400;
/// Minimum amount for a single milestone: 0.1 token unit at 7 decimal places.
pub const MIN_MILESTONE_AMOUNT: i128 = 1_000_000;
/// Maximum total escrow value: 10^18 stroops.
pub const MAX_ESCROW_TOTAL: i128 = 1_000_000_000_000_000_000; // 10^18
/// Minimum value actually released to the freelancer for a rating to count:
/// 1 token unit at 7 decimals (10x `MIN_MILESTONE_AMOUNT`). Sybil resistance
/// comes from this value threshold (farming reputation costs real value), not
/// from counterparty graph analysis.
pub const MIN_REPUTATION_VALUE: i128 = 10_000_000;
/// Escrows with `total_amount >= PANEL_THRESHOLD_AMOUNT` can only be settled
/// by the arbiter panel (`vote_resolution`), not by a single `resolve_dispute`
/// call. 10^12 base units (~100k tokens on a 7-decimal asset).
pub const PANEL_THRESHOLD_AMOUNT: i128 = 1_000_000_000_000;
/// Maximum number of members on the arbiter panel.
pub const PANEL_MAX_MEMBERS: u32 = 7;
/// Maximum number of distinct funders per escrow (`deposit_from` / `deposit_funds`).
pub const MAX_FUNDERS: u32 = 10;
/// Threshold for dispute outcome accounting (5,000 basis points, or 50%).
/// In dispute resolution, if freelancer_bps >= DISPUTE_WIN_THRESHOLD_BPS,
/// the outcome is counted as a win for the freelancer and a loss for the client; otherwise, the reverse.
pub const DISPUTE_WIN_THRESHOLD_BPS: u32 = 5_000;
/// Refundable dispute bond rate: 200 bps (2%) of the escrow total, paid by the
/// party opening a dispute and returned or forfeited on resolution.
pub const DISPUTE_BOND_BPS: i128 = 200;
/// Floor for the dispute bond. Kept at 0, so tiny escrows round down to no bond.
pub const DISPUTE_BOND_MIN: i128 = 0;
const PERSISTENT_TTL_THRESHOLD: u32 = 17_280; // ~1 day
const PERSISTENT_TTL_EXTEND: u32 = 518_400; // ~30 days
/// Grace period (in ledgers, ~30 days at ~5s per ledger) after which an unrated
/// terminal escrow may be compacted.
pub const THIRTY_DAYS_IN_LEDGERS: u32 = 518_400;
/// Maximum dispute evidence hashes each party may submit for one escrow.
pub const MAX_EVIDENCE_PER_PARTY: u32 = 5;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum EscrowError {
    /// Contract has already been initialized.
    AlreadyInitialized = 1,
    /// Contract has not been initialized yet.
    NotInitialized = 2,
    /// Caller is not authorized to perform this action.
    Unauthorized = 3,
    /// The requested operation category is currently paused.
    Paused = 4,
    /// No escrow exists for the given id.
    ContractNotFound = 5,
    /// Client and freelancer addresses are invalid (e.g. identical).
    InvalidParties = 6,
    /// Milestone list is empty or exceeds `MAX_MILESTONES`.
    InvalidMilestones = 7,
    /// Supplied amount or batch size is invalid (e.g. non-positive or out of bounds).
    InvalidAmount = 8,
    /// Deposit would exceed the escrow's total amount.
    OverFunded = 9,
    /// Escrow is not in a status that permits this operation.
    InvalidStatus = 10,
    /// Milestone index is out of range for this escrow.
    MilestoneNotFound = 11,
    /// Milestone has already been released.
    MilestoneAlreadyReleased = 12,
    /// Escrow does not hold enough funded balance to cover the payout.
    InsufficientFunds = 13,
    /// Dispute split basis points are invalid (must be `<= BPS_DENOMINATOR`).
    InvalidSplit = 14,
    /// Rating value is outside the allowed range (`1..=5`).
    InvalidRating = 15,
    /// Reputation has already been issued for this escrow.
    ReputationAlreadyIssued = 16,
    /// Checked arithmetic overflowed or underflowed.
    ArithmeticOverflow = 17,
    /// No rating record exists for the given escrow id.
    RatingNotFound = 18,
    /// Rating record has already been voided.
    RatingAlreadyVoided = 19,
    /// Requested state transition is not permitted.
    InvalidTransition = 20,
    /// Contract holds no surplus balance above liabilities for the token.
    NoSurplus = 21,
    /// Escrow is frozen by an administrator and cannot be mutated.
    EscrowFrozen = 22,
    /// Contract admin cannot be a party (client or freelancer) to an escrow.
    AdminCannotBeParty = 23,
    /// Milestone amount is below `MIN_MILESTONE_AMOUNT`.
    MilestoneTooSmall = 24,
    /// Escrow is not yet eligible for compaction into a receipt.
    NotCompactable = 25,
    /// Escrow has been compacted into a receipt; use `get_receipt` instead.
    EscrowCompacted = 26,
    /// Team payout split configuration is invalid (e.g. shares do not sum to `BPS_DENOMINATOR`).
    InvalidSplitConfig = 27,
    /// Sequential milestone cannot be released before all prior milestones.
    OutOfOrder = 28,
    /// Duplicate milestone index or member address supplied.
    DuplicateIndex = 29,
    /// Released value is below `MIN_REPUTATION_VALUE` required to issue reputation.
    BelowReputationThreshold = 30,
    /// Arbiter panel configuration (members or threshold) is invalid.
    InvalidPanel = 31,
    /// Escrow value meets or exceeds `PANEL_THRESHOLD_AMOUNT` and requires arbiter panel voting.
    PanelRequired = 32,
    /// Account already has (or already lacks) the specified role.
    RoleUnchanged = 33,
    /// Number of distinct funders would exceed `MAX_FUNDERS`.
    TooManyFunders = 34,
    /// Escrow funding window has elapsed and it can no longer be funded.
    FundingExpired = 35,
    /// Escrow funding window has not yet elapsed.
    NotExpired = 36,
    /// No pending change order or proposal exists for this escrow.
    ChangeOrderNotFound = 37,
    /// Metadata hash or payload is invalid.
    InvalidMetadata = 38,
    /// No WASM upgrade is currently scheduled.
    NoPendingUpgrade = 39,
    /// Scheduled WASM upgrade time-lock has not yet elapsed.
    UpgradeNotReady = 40,
    /// Review window duration is outside `[MIN_REVIEW_WINDOW_SECS, MAX_REVIEW_WINDOW_SECS]`.
    InvalidReviewWindow = 41,
    /// Milestone has not been submitted by the freelancer yet.
    MilestoneNotSubmitted = 42,
    /// Milestone review window has not yet elapsed.
    ReviewWindowActive = 43,
    /// The token moved a different amount than requested (fee-on-transfer,
    /// rebasing or misreporting token); see `transfer_checked`.
    TransferAmountMismatch = 44,
    /// Proposed admin address is invalid (e.g. same as current admin).
    InvalidAdmin = 45,
    /// No pending admin nomination exists to accept.
    NoPendingAdmin = 46,
    /// Emergency exit is not available (contract not paused long enough or invalid state).
    EmergencyExitNotAvailable = 47,
    /// Settlement proposal parameters do not match the pending proposal.
    SettlementMismatch = 48,
    /// Protocol fee exceeds `MAX_FEE_BPS`.
    FeeTooHigh = 49,
    /// Stream vesting schedule is invalid (e.g. duration below `MIN_STREAM_SECS`).
    InvalidSchedule = 50,
    // NOTE: the Soroban contract spec caps an error enum at 50 cases, so new
    // failure modes reuse the closest existing code (append-only numbering).
}

#[contracttype]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ContractStatus {
    Created,
    Funded,
    Completed,
    Disputed,
    Resolved,
    Cancelled,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Milestone {
    pub amount: i128,
    pub released: bool,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EscrowContract {
    pub id: u64,
    pub client: Address,
    pub freelancer: Address,
    pub token: Address,
    pub milestones: Vec<Milestone>,
    pub total_amount: i128,
    pub funded_amount: i128,
    pub released_amount: i128,
    /// Amount refunded to the client when the escrow closed (cancel / dispute split).
    pub refunded_amount: i128,
    pub status: ContractStatus,
    pub reputation_issued: bool,
}

/// Read-only view of an escrow's status and derived balances.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EscrowSummary {
    pub id: u64,
    pub status: ContractStatus,
    pub total_amount: i128,
    pub funded_amount: i128,
    pub released_amount: i128,
    pub held: i128,
    pub remaining_to_fund: i128,
    pub milestones_total: u32,
    pub milestones_released: u32,
    pub milestones_reclaimed: u32,
    pub milestones_submitted: u32,
    pub next_unreleased: Option<u32>,
    pub next_release_affordable: bool,
    pub committed: i128,
}

/// Compact record kept for a terminal escrow after `compact_escrow`.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EscrowReceipt {
    pub id: u64,
    pub client: Address,
    pub freelancer: Address,
    pub token: Address,
    pub total_amount: i128,
    pub released_amount: i128,
    pub refunded_amount: i128,
    pub status: ContractStatus,
    pub milestone_count: u32,
    pub closed_at: u64,
    pub reputation_issued: bool,
}

#[contracttype]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Reputation {
    pub completed_contracts: u32,
    pub total_rating: u32,
}

/// Per-milestone lifecycle state (`get_milestone_status`). Tracked beside the
/// stored `Milestone` (whose `released` flag stays authoritative) so the stored
/// escrow layout does not change.
#[contracttype]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MilestoneStatus {
    /// Not submitted yet.
    Pending,
    /// Freelancer submitted; awaiting approval or review-window expiry.
    Submitted,
    /// Paid to the freelancer.
    Released,
}

/// Versioned storage envelope for `EscrowContract`. Every new layout adds a
/// variant; `upgrade_to_latest` is the single place converting old variants.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StoredEscrow {
    V1(EscrowContract),
}

/// Converts any historical `StoredEscrow` variant into the current `EscrowContract`.
pub fn upgrade_to_latest(s: StoredEscrow) -> EscrowContract {
    match s {
        StoredEscrow::V1(c) => c,
    }
}

/// An in-flight upgrade request placed by the admin.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingUpgrade {
    /// The WASM hash that will be installed.
    pub wasm_hash: BytesN<32>,
    /// The earliest ledger timestamp at which `execute_upgrade` may succeed.
    pub eta: u64,
}

/// An in-flight protocol fee / treasury change scheduled by the admin.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingFeeChange {
    pub fee_bps: u32,
    pub treasury: Address,
    /// The earliest ledger timestamp at which `execute_fee_change` may succeed.
    pub eta: u64,
}

/// An in-flight arbiter panel change scheduled by the admin.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingPanelChange {
    pub members: Vec<Address>,
    pub threshold: u32,
    /// The earliest ledger timestamp at which `execute_panel_change` may succeed.
    pub eta: u64,
}

/// Schema version carried as the first topic of every structured event.
pub const EVENT_SCHEMA_V: u32 = 1;
/// Schema version for v2 escrow lifecycle events (settle/top_up/early_exit).
pub const EVENT_SCHEMA_VERSION: u32 = 2;

/// `(1, "created", id)` — a new escrow was created.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CreatedEvent {
    pub client: Address,
    pub freelancer: Address,
    pub token: Address,
    pub total: i128,
    pub milestone_count: u32,
}

/// `(1, "deposit", id)` — tokens were deposited into an escrow.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DepositEvent {
    pub from: Address,
    pub amount: i128,
    pub funded_amount: i128,
    pub status: ContractStatus,
}

/// `(1, "release", id)` — a milestone was paid out.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseEvent {
    pub index: u32,
    pub amount: i128,
    pub to: Address,
    pub released_amount: i128,
    pub status: ContractStatus,
    /// Protocol fee deducted from `amount` (sent to the treasury).
    pub fee: i128,
}

/// `(1, "dispute", id)` — a party opened a dispute.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisputeEvent {
    pub by: Address,
    pub status: ContractStatus,
    pub bond: i128,
}

/// `(1, "resolved", id)` — a dispute was settled.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedEvent {
    pub to_freelancer: i128,
    pub to_client: i128,
    pub status: ContractStatus,
    pub bond_recipient: Option<Address>,
    pub bond: i128,
}

/// `(1, "dsp_tmo", id)` — a dispute timed out and was split by
/// `resolve_expired_dispute` instead of adjudicated.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisputeTimeoutEvent {
    /// Ledger timestamp at which the dispute was opened.
    pub opened_at: u64,
    /// Freelancer share of the held balance, in basis points.
    pub split_bps: u32,
}

/// `(1, "cancel", id)` — the client cancelled; `refund` went back to the
/// funders (the client, or pro-rata to sponsors, see `get_funders`).
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CancelEvent {
    pub refund: i128,
    pub to: Address,
    pub status: ContractStatus,
}

/// `(1, "rep", id)` — the client rated the freelancer.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReputationEvent {
    pub freelancer: Address,
    pub rating: u32,
    pub completed_contracts: u32,
    pub total_rating: u32,
    pub weight: i128,
}

/// `(1, "complete", id)` — the last milestone was released.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompletedEvent {
    pub released_amount: i128,
}

/// `(1, "submit", id)` — the freelancer submitted a milestone for review.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubmitEvent {
    pub index: u32,
    pub submitted_at: u64,
}

/// `(1, "claim", id)` — the freelancer claimed a submitted milestone after the review window.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaimEvent {
    pub index: u32,
    pub amount: i128,
}

/// `(1, "claimable")` — a payout whose token transfer failed was recorded as a
/// claimable credit for `recipient` instead of reverting the operation.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaimableEvent {
    pub recipient: Address,
    pub token: Address,
    pub amount: i128,
}

/// `(1, "rel_part", id)` — the client released a partial amount of a milestone.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PartialReleaseEvent {
    pub index: u32,
    pub amount: i128,
    pub remaining: i128,
}

/// `(1, "rel_batch", id)` — the client released multiple milestones in one batch.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BatchReleaseEvent {
    pub count: u32,
    pub total: i128,
}

/// `(1, "deliver", id)` — the freelancer recorded a delivery hash for a milestone.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeliverEvent {
    pub index: u32,
    pub delivery_hash: BytesN<32>,
}

/// `(1, "bonus", id)` — the client paid a direct bonus/tip to the freelancer.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BonusEvent {
    pub amount: i128,
    pub cumulative: i128,
}

/// `(1, "terms", id)` — the client committed the job terms hash.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TermsEvent {
    pub terms_hash: BytesN<32>,
}

/// `(1, "evidence", id)` — a party submitted a dispute evidence hash.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvidenceEvent {
    pub submitter: Address,
    pub evidence_hash: BytesN<32>,
    pub submitted_at: u64,
}

/// `(1, "adm_prop")` — current admin nominated a new admin.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdminProposedEvent {
    pub current: Address,
    pub new_admin: Address,
}

/// `(1, "adm_acc")` — pending admin accepted control.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdminAcceptedEvent {
    pub old_admin: Address,
    pub new_admin: Address,
}

/// `(1, "adm_cncl")` — current admin cancelled a pending nomination.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdminCancelledEvent {
    pub pending: Address,
}

/// `(1, "role_set")` — admin granted or revoked a role.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoleSetEvent {
    pub role: Role,
    pub account: Address,
    pub member: bool,
}

/// `(1, "pause")` — granular pause bitmask was updated.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PauseFlagsEvent {
    pub flags: u32,
}

/// `(1, "fee_set")` — protocol fee and treasury were updated immediately.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FeeSetEvent {
    pub fee_bps: u32,
    pub treasury: Address,
}

/// `(1, "fee_sched")` — a timelocked protocol fee change was scheduled.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FeeScheduledEvent {
    pub fee_bps: u32,
    pub treasury: Address,
    pub eta: u64,
}

/// `(1, "fee_cncl")` — a scheduled protocol fee change was cancelled.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FeeCancelledEvent {
    pub fee_bps: u32,
    pub treasury: Address,
}

/// `(1, "fee_exec")` — a scheduled protocol fee change was executed.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FeeExecutedEvent {
    pub fee_bps: u32,
    pub treasury: Address,
}

/// `(1, "max_open")` — per-client open-escrow cap was updated.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MaxOpenEscrowsEvent {
    pub max: u32,
}

/// `(1, "tok_allow")` — a token was added to or removed from the settlement-token allowlist.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TokenAllowedEvent {
    pub token: Address,
    pub allowed: bool,
}

/// `(1, "allowlist")` — token-allowlist enforcement mode was toggled.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AllowlistEnabledEvent {
    pub enabled: bool,
}

/// `(1, "panel")` — arbiter panel configuration was updated.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PanelEvent {
    pub member_count: u32,
    pub threshold: u32,
}

/// `(1, "upg_sched")` — a timelocked contract upgrade was scheduled.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpgradeScheduledEvent {
    pub wasm_hash: BytesN<32>,
    pub eta: u64,
}

/// `(1, "upg_cncl")` — a scheduled contract upgrade was cancelled.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpgradeCancelledEvent {
    pub wasm_hash: BytesN<32>,
}

/// `(1, "upgraded")` — a scheduled contract upgrade was executed.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpgradedEvent {
    pub wasm_hash: BytesN<32>,
    pub new_version: u32,
}

/// `(1, "sweep")` — untracked token surplus was swept to a recipient.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SweepEvent {
    pub token: Address,
    pub to: Address,
    pub surplus: i128,
}

/// `(1, "chg_prop", id)` — the client proposed a change order.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangeOrderProposedEvent {
    pub added: u32,
    pub added_total: i128,
}

/// `(1, "chg_ord", id)` — the freelancer accepted the change order.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangeOrderAcceptedEvent {
    pub added: u32,
    pub added_total: i128,
}

/// `(1, "chg_rej", id)` — the freelancer rejected the pending change order.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangeOrderRejectedEvent {
    pub id: u64,
}

/// `(1, "m_due", id)` — the client committed (or cleared) milestone due dates.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MilestoneDueEvent {
    pub dates: Vec<u64>,
}

/// `(1, "reclaim", id)` — the client reclaimed an overdue milestone.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MilestoneReclaimedEvent {
    pub index: u32,
    pub refund: i128,
}

/// `(1, "payout", id)` — the freelancer redirected the payout address.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PayoutAddressEvent {
    /// Previous payee (the freelancer when nothing was set yet).
    pub previous: Address,
    pub payout: Address,
}

/// `(1, "team", id)` — the freelancer configured a team split.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TeamSplitEvent {
    pub payees: u32,
}

/// `(1, "seq", id)` — a sequential escrow was created.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SequentialEvent {
    pub sequential: bool,
}

/// `(1, "frozen", id)` — the admin froze the escrow.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrozenEvent {
    pub reason: Symbol,
}

/// `(1, "unfrozen", id)` — the admin unfroze the escrow.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnfrozenEvent {
    pub id: u64,
}

/// `(1, "compact", id)` — a terminal escrow was compacted into a receipt.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompactedEvent {
    pub id: u64,
}

/// `(1, "migrated")` — `migrate_escrows` moved legacy escrow entries.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MigratedEvent {
    pub migrated: u32,
}

/// `(1, "rep_cli", id)` — the freelancer rated the client.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClientRatingEvent {
    pub client: Address,
    pub rating: u32,
}

/// `(1, "rep_void", id)` — the admin voided a freelancer rating.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RatingVoidedEvent {
    pub freelancer: Address,
    pub rating: u32,
    pub reason: Symbol,
}

/// `(1, "voted", id)` — one arbiter panel member recorded a split vote.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PanelVoteEvent {
    pub member: Address,
    pub freelancer_bps: u32,
}

/// `(1, "vote", id)` — a counted vote after the panel reached its threshold.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PanelVoteTallyEvent {
    pub voter: Address,
    pub freelancer_bps: u32,
}

/// `(1, "arb_prop", id)` — the client proposed an arbiter for a specific escrow.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArbiterProposedEvent {
    pub arbiter: Address,
    pub proposed_by: Address,
}

/// `(1, "arb_set", id)` — the freelancer accepted the arbiter proposal; arbiter is now active.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArbiterSetEvent {
    pub arbiter: Address,
}

/// `(1, "mdisp", id)` — a party opened a milestone-scoped dispute.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MilestoneDisputeEvent {
    pub index: u32,
    pub opener: Address,
    pub remaining: i128,
    pub bond: i128,
}

/// `(1, "mres", id)` — a milestone-scoped dispute was settled.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MilestoneResolvedEvent {
    pub index: u32,
    pub freelancer_bps: u32,
    pub to_freelancer: i128,
    pub to_client: i128,
    pub bond: i128,
    pub bond_recipient: Address,
}

/// A pending two-party mutual settlement proposal.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettlementProposal {
    pub proposer: Address,
    pub freelancer_amount: i128,
    pub created_at: u64,
}

/// Linear vesting schedule of a stream escrow (see `create_stream`).
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stream {
    pub start: u64,
    pub end: u64,
    pub withdrawn: i128,
    pub stopped_at: Option<u64>,
}

/// A pending mutual amendment of milestone amounts.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Amendment {
    pub proposer: Address,
    pub new_amounts: Vec<i128>,
    pub nonce: u32,
}

/// Minimum stream duration: 1 hour.
pub const MIN_STREAM_SECS: u64 = 3_600;

/// Delegated operational roles. The admin implicitly holds every role.
#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    Pauser,
    Resolver,
}

/// Admin-managed arbiter panel that settles high-value disputes by M-of-N vote.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Panel {
    pub members: Vec<Address>,
    pub threshold: u32,
}

/// Value-weighted reputation: each rating is weighted by the escrow's released amount.
#[contracttype]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WeightedReputation {
    pub weighted_rating_sum: i128,
    pub weight_total: i128,
    pub rated_contracts: u32,
}

#[contracttype]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Outcomes {
    pub disputes_opened: u32,
    pub disputes_won: u32,
    pub disputes_lost: u32,
    pub cancellations: u32,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RatingRecord {
    pub freelancer: Address,
    pub rating: u32,
    pub issued_at: u64,
    pub voided: bool,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClientRatingRecord {
    pub client: Address,
    pub rating: u32,
    pub issued_at: u64,
    pub voided: bool,
}

#[contracttype]
#[derive(Clone)]
enum DataKey {
    Admin,
    Paused,
    NextId,
    /// Legacy key (pre-versioning); kept so old entries remain addressable.
    Contract(u64),
    Reputation(Address),
    Outcomes(Address),
    Rating(u64),
    Bonus(u64),
    BonusTotal(Address),
    Liability(Address),
    Payout(u64),
    Frozen(u64),
    ClosedAt(u64),
    Receipt(u64),
    Team(u64),
    ClientReputation(Address),
    ClientRated(u64),
    ClientRating(u64),
    Sequential(u64),
    WeightedRep(Address),
    RatingWeight(u64),
    Panel,
    Votes(u64),
    RoleMember(Role, Address),
    Funders(u64),
    FundBy(u64),
    ChangeOrder(u64),
    /// Proposed due dates for a pending change order's appended milestones.
    ChangeOrderDue(u64),
    MilestonePaid(u64, u32),
    Terms(u64),
    MilestoneSpecs(u64),
    Delivery(u64, u32),
    DisputeBond(u64),
    Version,
    PendingUpgrade,
    /// Current versioned key: `StoredEscrow` envelope.
    ContractV(u64),
    /// Ledger timestamp at which the freelancer submitted a milestone.
    Submitted(u64, u32),
    ReviewWindow(u64),
    PendingAdmin,
    /// Ledger timestamp at which the current continuous pause began.
    PausedAt,
    /// Accumulated paused seconds across all pause cycles. Reset only after the
    /// contract stays fully unpaused for EMERGENCY_EXIT_DELAY_SECS.
    AccumulatedPausedSecs,
    /// Ledger timestamp at which the contract most recently became fully unpaused.
    UnpausedAt,
    Resigned(u64),
    Settlement(u64),
    PauseFlags,
    FeeBps,
    Treasury,
    /// Fee rate (bps) snapshotted for an escrow at creation.
    EscrowFee(u64),
    /// Number of escrows created by this client.
    ClientEscrows(Address),
    /// Number of escrows created for this freelancer.
    FreelancerEscrows(Address),
    /// Page of escrow ids (at most `ESCROW_INDEX_PAGE_SIZE`) for a client.
    ClientPage(Address, u32),
    /// Page of escrow ids (at most `ESCROW_INDEX_PAGE_SIZE`) for a freelancer.
    FreelancerPage(Address, u32),
    /// Linear vesting schedule of a stream escrow.
    Stream(u64),
    Amendment(u64),
    AmendNonce(u64),
    /// Marks escrows created by this version as requiring freelancer acceptance.
    AcceptanceRequired(u64),
    /// Whether the freelancer accepted the escrow terms.
    Accepted(u64),
    PendingFeeChange,
    /// Ledger timestamp at which the current dispute was opened.
    DisputeOpenedAt(u64),
    /// Optional per-milestone due dates (ledger timestamps), index-aligned with
    /// `milestones`. Absent means no deadline was agreed for this escrow.
    MilestoneDue(u64),
    /// Set once the client reclaimed an overdue, unsubmitted milestone.
    MilestoneReclaimed(u64, u32),
    /// Whether `Address` is allowlisted as an escrow settlement token.
    AllowedToken(Address),
    /// Whether the token allowlist is enforced during escrow creation.
    AllowlistEnabled,
    /// Number of currently open (non-terminal) escrows created by this client.
    OpenCount(Address),
    /// Configured per-client open-escrow cap; `0` means unlimited.
    MaxOpenEscrows,
    /// Dispute evidence `(submitter, hash, submitted_at)` in submission order.
    Evidence(u64),
    PendingPanel,
    /// Optional vesting cliff timestamp for a stream escrow.
    StreamCliff(u64),
    /// Unclaimed credit `(recipient, token)` for a payout whose transfer failed.
    Claimable(Address, Address),
    /// Number of escrows the freelancer resigned from. Kept in its own key (not
    /// in `Outcomes`) so existing `Outcomes` entries keep decoding.
    Resignations(Address),
    /// Whether the freelancer acknowledged the escrow's current due dates.
    MilestoneDueAck(u64),
    /// Cursor `(next_start, open_so_far)` for an in-progress open-count backfill.
    OpenCountBackfill(Address),
    /// Confirmed per-escrow arbiter address (set once both parties consent).
    Arbiter(u64),
    /// Pending arbiter proposal made by the client but not yet accepted.
    PendingArbiter(u64),
    /// Open milestone-scoped dispute `(opener, remaining, bond)` locking a
    /// single milestone; see `open_milestone_dispute`.
    MilestoneDispute(u64, u32),
}

#[contract]
pub struct Escrow;

fn admin(env: &Env) -> Result<Address, EscrowError> {
    env.storage()
        .instance()
        .get(&DataKey::Admin)
        .ok_or(EscrowError::NotInitialized)
}

fn require_admin(env: &Env) -> Result<Address, EscrowError> {
    let a = admin(env)?;
    a.require_auth();
    // Every admin entry point keeps the instance (Admin, NextId, flags) alive.
    bump_instance(env);
    Ok(a)
}

fn validate_panel(members: &Vec<Address>, threshold: u32) -> Result<(), EscrowError> {
    let len = members.len();
    if threshold == 0 || threshold > len || len > PANEL_MAX_MEMBERS {
        return Err(EscrowError::InvalidPanel);
    }
    for i in 0..len {
        let member = members.get(i).unwrap();
        if members.slice(i + 1..).iter().any(|other| other == member) {
            return Err(EscrowError::InvalidPanel);
        }
    }
    Ok(())
}

fn holds_role(env: &Env, role: Role, account: &Address) -> bool {
    if let Ok(admin_addr) = admin(env) {
        if admin_addr == *account {
            return true;
        }
    }
    env.storage()
        .persistent()
        .get::<_, bool>(&DataKey::RoleMember(role, account.clone()))
        .unwrap_or(false)
}

fn set_role(env: &Env, role: Role, account: Address, member: bool) -> Result<(), EscrowError> {
    require_admin(env)?;
    let key = DataKey::RoleMember(role, account.clone());
    let current = env
        .storage()
        .persistent()
        .get::<_, bool>(&key)
        .unwrap_or(false);
    if current == member {
        return Err(EscrowError::RoleUnchanged);
    }
    env.storage().persistent().set(&key, &member);
    env.storage()
        .persistent()
        .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
    events::role_set(env, role, &account, member);
    Ok(())
}

/// Current pause bitmask. Backwards compatible: with no stored flags, a
/// legacy `Paused == true` means `PAUSE_ALL`.
fn pause_flags(env: &Env) -> u32 {
    if let Some(flags) = env.storage().instance().get::<_, u32>(&DataKey::PauseFlags) {
        return flags;
    }
    if env
        .storage()
        .instance()
        .get::<_, bool>(&DataKey::Paused)
        .unwrap_or(false)
    {
        PAUSE_ALL
    } else {
        0
    }
}

/// Stores the pause bitmask (and the legacy boolean), tracking accumulated
/// paused seconds for the emergency-exit clock.
///
/// - On pause (transition unpaused -> paused): records PausedAt, keeps
///   AccumulatedPausedSecs unchanged.
/// - On unpause (paused -> unpaused): adds the elapsed time since PausedAt to
///   AccumulatedPausedSecs, records UnpausedAt. If the contract has been fully
///   unpaused for >= EMERGENCY_EXIT_DELAY_SECS, the accumulator resets to 0.
fn write_pause_flags(env: &Env, flags: u32) {
    let was_paused = pause_flags(env) != 0;
    env.storage().instance().set(&DataKey::PauseFlags, &flags);
    env.storage().instance().set(&DataKey::Paused, &(flags != 0));
    if flags != 0 && !was_paused {
        // Transition: unpaused -> paused. Record the start of a new pause cycle.
        env.storage()
            .instance()
            .set(&DataKey::PausedAt, &env.ledger().timestamp());
        // Keep AccumulatedPausedSecs unchanged; the elapsed time from the
        // previous pause cycle was already added on the last unpause.
    } else if flags == 0 {
        // Transition: paused -> unpaused. Accumulate the elapsed time.
        let paused_at: Option<u64> = env.storage().instance().get(&DataKey::PausedAt);
        if let Some(at) = paused_at {
            let elapsed = env.ledger().timestamp().checked_sub(at);
            let accumulated: u64 = env
                .storage()
                .instance()
                .get::<_, u64>(&DataKey::AccumulatedPausedSecs)
                .unwrap_or(0);
            let new_accumulated = elapsed
                .checked_add(accumulated)
                .ok_or_else(|| {
                    // Arithmetic overflow - this should not happen in practice
                    // since elapsed < EMERGENCY_EXIT_DELAY_SECS and accumulated
                    // is already bounded, but we guard against it anyway.
                    escrow_contract::EscrowError::ArithmeticOverflow
                })
                .unwrap();
            env.storage()
                .instance()
                .set(&DataKey::AccumulatedPausedSecs, &new_accumulated);
        }
        // Record when the contract became fully unpaused.
        env.storage()
            .instance()
            .set(&DataKey::UnpausedAt, &env.ledger().timestamp());

        // If the contract has been fully unpaused for the cooldown period,
        // reset the accumulated pause clock so emergency_withdraw becomes
        // available again.
        let cooldown_met: bool = env
            .storage()
            .instance()
            .get::<_, u64>(&DataKey::UnpausedAt)
            .map(|unpaused_at| {
                let now = env.ledger().timestamp();
                now >= unpaused_at
                    .checked_add(EMERGENCY_EXIT_DELAY_SECS)
                    .unwrap_or(0)
            })
            .unwrap_or(false);
        if cooldown_met {
            env.storage()
                .instance()
                .remove(&DataKey::AccumulatedPausedSecs);
            env.storage().instance().remove(&DataKey::UnpausedAt);
        }
    }
}

/// Fails with `Paused` when the operation category `op` is paused.
fn require_not_paused(env: &Env, op: u32) -> Result<(), EscrowError> {
    if pause_flags(env) & op != 0 {
        return Err(EscrowError::Paused);
    }
    // Every gated (mutating) entry point keeps the instance alive.
    bump_instance(env);
    Ok(())
}

fn escrow_frozen(env: &Env, id: u64) -> bool {
    env.storage()
        .persistent()
        .get(&DataKey::Frozen(id))
        .unwrap_or(false)
}

fn require_not_frozen(env: &Env, id: u64) -> Result<(), EscrowError> {
    if escrow_frozen(env, id) {
        return Err(EscrowError::EscrowFrozen);
    }
    Ok(())
}

/// Loads an escrow: the versioned `ContractV` entry first, falling back to the
/// legacy `Contract` key. Never writes; the next `save` performs the lazy migration.
///
/// A compacted escrow no longer has either entry, only its receipt, so this
/// returns `EscrowCompacted` rather than the misleading `ContractNotFound`.
/// Every entrypoint that loads an escrow therefore reports compaction the same
/// way; ids that never existed still fail with `ContractNotFound`.
fn load(env: &Env, id: u64) -> Result<EscrowContract, EscrowError> {
    if let Some(stored) = env
        .storage()
        .persistent()
        .get::<_, StoredEscrow>(&DataKey::ContractV(id))
    {
        return Ok(upgrade_to_latest(stored));
    }
    if let Some(legacy) = env
        .storage()
        .persistent()
        .get::<_, EscrowContract>(&DataKey::Contract(id))
    {
        return Ok(legacy);
    }
    if is_compacted(env, id) {
        return Err(EscrowError::EscrowCompacted);
    }
    Err(EscrowError::ContractNotFound)
}

/// Whether an escrow entry exists under either the versioned or the legacy key.
fn escrow_exists(env: &Env, id: u64) -> bool {
    env.storage().persistent().has(&DataKey::ContractV(id))
        || env.storage().persistent().has(&DataKey::Contract(id))
}

fn summarize(env: &Env, c: &EscrowContract) -> Result<EscrowSummary, EscrowError> {
    let mut milestones_released = 0u32;
    let mut milestones_reclaimed = 0u32;
    let mut milestones_submitted = 0u32;
    let mut next_unreleased: Option<u32> = None;
    for (i, m) in c.milestones.iter().enumerate() {
        if m.released {
            milestones_released += 1;
        } else {
            let index = i as u32;
            if is_reclaimed(env, c.id, index) {
                milestones_reclaimed += 1;
            }
            if submitted_at(env, c.id, index).is_some() {
                milestones_submitted += 1;
            }
            if next_unreleased.is_none() {
                next_unreleased = Some(index);
            }
        } else if next_unreleased.is_none() && !is_reclaimed(env, c.id, i as u32) {
        }
    }
    // Checked subtraction: a corrupt legacy record yields `ArithmeticOverflow`
    // instead of trapping. Batch callers skip such a record; single-id callers
    // propagate the error.
    let held = c
        .funded_amount
        .checked_sub(c.released_amount)
        .ok_or(EscrowError::ArithmeticOverflow)?;
    let remaining_to_fund = c
        .total_amount
        .checked_sub(c.funded_amount)
        .ok_or(EscrowError::ArithmeticOverflow)?;
    let next_release_affordable = match next_unreleased {
        Some(index) => c.milestones.get(index).map(|m| held >= m.amount).unwrap_or(false),
        None => false,
    };
    let committed = submitted_backing(env, c)?.min(held);
    Ok(EscrowSummary {
        id: c.id,
        status: c.status,
        total_amount: c.total_amount,
        funded_amount: c.funded_amount,
        released_amount: c.released_amount,
        held,
        remaining_to_fund,
        milestones_total: c.milestones.len(),
        milestones_released,
        milestones_reclaimed,
        milestones_submitted,
        next_unreleased,
        next_release_affordable,
        committed,
    })
}

/// Writes the newest envelope variant under `ContractV` (TTL bumped on the new
/// key only) and drops any legacy entry: this is the lazy migration.
fn save(env: &Env, c: &EscrowContract) {
    let key = DataKey::ContractV(c.id);
    env.storage()
        .persistent()
        .set(&key, &StoredEscrow::V1(c.clone()));
    env.storage()
        .persistent()
        .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
    let legacy = DataKey::Contract(c.id);
    if env.storage().persistent().has(&legacy) {
        env.storage().persistent().remove(&legacy);
    }
    bump_instance(env);
}

/// Extends a persistent entry's TTL if it exists.
fn extend_if_present(env: &Env, key: &DataKey) -> bool {
    if env.storage().persistent().has(key) {
        env.storage()
            .persistent()
            .extend_ttl(key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        true
    } else {
        false
    }
}

fn bump_instance(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
}

/// Transfers `amount` and, whenever the contract is on either side, verifies
/// its token balance moved by exactly `amount`. Fee-on-transfer, rebasing or
/// misreporting tokens would otherwise let recorded balances drift above what
/// the contract holds, and later payouts would spend other escrows' tokens.
/// Any mismatch fails with `TransferAmountMismatch`, reverting the whole call.
///
/// This reverts when the token transfer itself fails. Outgoing
/// contract-to-recipient payouts use [`transfer_payout`] instead, which records
/// a claimable credit for a recipient that cannot receive rather than blocking
/// the operation.
fn transfer_checked(
    env: &Env,
    token_addr: &Address,
    from: &Address,
    to: &Address,
    amount: i128,
) -> Result<(), EscrowError> {
    if amount <= 0 {
        return Ok(());
    }
    let this = env.current_contract_address();
    let client = token::Client::new(env, token_addr);
    let touches_contract = *from == this || *to == this;
    let before = if touches_contract {
        client.balance(&this)
    } else {
        0
    };
    client.transfer(from, to, &amount);
    if touches_contract {
        let after = client.balance(&this);
        let delta = if *to == this {
            after.checked_sub(before)
        } else {
            before.checked_sub(after)
        }
        .ok_or(EscrowError::TransferAmountMismatch)?;
        if delta != amount {
            return Err(EscrowError::TransferAmountMismatch);
        }
    }
    Ok(())
}

/// Pays `amount` out of the contract to `to`. Unlike [`transfer_checked`], a
/// recipient that cannot receive (deauthorized or missing trustline on a
/// Stellar asset, etc.) does not block the whole operation: the amount is
/// recorded as a claimable credit for `to` (see [`Escrow::claim_funds`]) and
/// stays in the token liability until claimed. Successful transfers keep the
/// [`EscrowError::TransferAmountMismatch`] balance-delta check.
fn transfer_payout(
    env: &Env,
    token_addr: &Address,
    to: &Address,
    amount: i128,
) -> Result<(), EscrowError> {
    if amount <= 0 {
        return Ok(());
    }
    let this = env.current_contract_address();
    let client = token::Client::new(env, token_addr);
    let before = client.balance(&this);
    if !matches!(client.try_transfer(&this, to, &amount), Ok(Ok(()))) {
        // Recipient cannot receive: hold the amount as a claimable credit.
        return credit_claimable(env, to, token_addr, amount);
    }
    let after = client.balance(&this);
    let delta = before
        .checked_sub(after)
        .ok_or(EscrowError::TransferAmountMismatch)?;
    if delta != amount {
        return Err(EscrowError::TransferAmountMismatch);
    }
    Ok(())
}

// Liability helper functions: aggregate per-token amount the contract owes to live escrows.
fn liability_of(env: &Env, token: &Address) -> i128 {
    env.storage()
        .persistent()
        .get(&DataKey::Liability(token.clone()))
        .unwrap_or(0)
}

fn set_liability(env: &Env, token: &Address, value: i128) {
    let key = DataKey::Liability(token.clone());
    env.storage().persistent().set(&key, &value);
    env.storage()
        .persistent()
        .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
}

fn add_liability(env: &Env, token: &Address, amount: i128) -> Result<(), EscrowError> {
    let updated = liability_of(env, token)
        .checked_add(amount)
        .ok_or(EscrowError::ArithmeticOverflow)?;
    set_liability(env, token, updated);
    Ok(())
}

fn sub_liability(env: &Env, token: &Address, amount: i128) -> Result<(), EscrowError> {
    let updated = liability_of(env, token)
        .checked_sub(amount)
        .ok_or(EscrowError::ArithmeticOverflow)?;
    set_liability(env, token, updated);
    Ok(())
}

/// Outstanding claimable credit `(recipient, token)` a recipient has not yet claimed.
fn claimable_of(env: &Env, recipient: &Address, token: &Address) -> i128 {
    env.storage()
        .persistent()
        .get(&DataKey::Claimable(recipient.clone(), token.clone()))
        .unwrap_or(0)
}

/// Records `amount` as a claimable credit for `recipient` after a payout
/// transfer failed. The amount stays in the token liability until claimed (see
/// [`Escrow::claim_funds`]) so `sweep_surplus` can never take it.
fn credit_claimable(
    env: &Env,
    recipient: &Address,
    token: &Address,
    amount: i128,
) -> Result<(), EscrowError> {
    if amount <= 0 {
        return Ok(());
    }
    let key = DataKey::Claimable(recipient.clone(), token.clone());
    let updated = claimable_of(env, recipient, token)
        .checked_add(amount)
        .ok_or(EscrowError::ArithmeticOverflow)?;
    env.storage().persistent().set(&key, &updated);
    env.storage()
        .persistent()
        .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
    add_liability(env, token, amount)?;
    events::claimable(env, recipient, token, amount);
    Ok(())
}

/// Solvency invariant (test + debug only): the contract's token balance covers all liabilities.
#[cfg(any(test, debug_assertions))]
fn assert_solvent(env: &Env, token: &Address) {
    let balance = token::Client::new(env, token).balance(&env.current_contract_address());
    let liability = liability_of(env, token);
    assert!(
        balance >= liability,
        "Solvency invariant violated: balance {} < liability {}",
        balance,
        liability
    );
}

/// Returns the address that should receive freelancer payouts for `c`.
///
/// If the freelancer has set a dedicated payout address via
/// [`Escrow::set_payout_address`] it is returned; otherwise payouts go to the
/// freelancer's own address (`c.freelancer`). Reputation always accrues to
/// `c.freelancer` regardless of the payout address.
fn payee(env: &Env, c: &EscrowContract) -> Address {
    env.storage()
        .persistent()
        .get(&DataKey::Payout(c.id))
        .unwrap_or_else(|| c.freelancer.clone())
}

/// Records the ledger sequence at which an escrow entered a terminal status.
/// Records the ledger sequence at which an escrow entered a terminal status and
/// releases the client's open-escrow slot. Every terminal transition calls this
/// exactly once; the open counter decrement is clamped at zero.
fn record_closed_at(env: &Env, c: &EscrowContract) {
    let key = DataKey::ClosedAt(c.id);
    env.storage()
        .persistent()
        .set(&key, &u64::from(env.ledger().sequence()));
    env.storage()
        .persistent()
        .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
    drop_open_escrows(env, &c.client);
}

/// Configured per-client concurrent open-escrow cap; `0` means unlimited (the
/// default, so existing behaviour is unchanged until an admin sets a cap).
fn max_open_escrows(env: &Env) -> u32 {
    env.storage()
        .instance()
        .get(&DataKey::MaxOpenEscrows)
        .unwrap_or(0)
}

/// Number of currently open (non-terminal) escrows created by `client`.
fn open_escrows(env: &Env, client: &Address) -> u32 {
    env.storage()
        .persistent()
        .get(&DataKey::OpenCount(client.clone()))
        .unwrap_or(0)
}

fn write_open_escrows(env: &Env, client: &Address, count: u32) {
    let key = DataKey::OpenCount(client.clone());
    env.storage().persistent().set(&key, &count);
    env.storage()
        .persistent()
        .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
}

/// Increments the client's open-escrow counter after a successful creation (or
/// a change-order reopen).
fn bump_open_escrows(env: &Env, client: &Address) -> Result<(), EscrowError> {
    let count = open_escrows(env, client)
        .checked_add(1)
        .ok_or(EscrowError::ArithmeticOverflow)?;
    write_open_escrows(env, client, count);
    Ok(())
}

/// Decrements the client's open-escrow counter on a terminal transition. Never
/// underflows: at zero it leaves the counter untouched.
fn drop_open_escrows(env: &Env, client: &Address) {
    let count = open_escrows(env, client);
    if count > 0 {
        write_open_escrows(env, client, count - 1);
    }
}

/// Fails with `InvalidStatus` when `client` already holds the configured maximum
/// number of open escrows (`0` = unlimited). The error enum is at its 50-case
/// Soroban limit, so the cap reuses the closest existing code.
fn require_open_escrow_slot(env: &Env, client: &Address) -> Result<(), EscrowError> {
    let max = max_open_escrows(env);
    if max != 0 && open_escrows(env, client) >= max {
        return Err(EscrowError::InvalidStatus);
    }
    Ok(())
}

fn is_compacted(env: &Env, id: u64) -> bool {
    env.storage().persistent().has(&DataKey::Receipt(id))
}

fn team_split(env: &Env, id: u64) -> Vec<(Address, u32)> {
    env.storage()
        .persistent()
        .get(&DataKey::Team(id))
        .unwrap_or_else(|| Vec::new(env))
}

/// Distributes `amount` across fixed basis-point shares. Each share is rounded
/// down and the remainder is added to the first (lead) payee, so the sum of all
/// transfers is always exactly `amount`.
fn distribute(
    env: &Env,
    token_addr: &Address,
    payees: &Vec<(Address, u32)>,
    amount: i128,
) -> Result<(), EscrowError> {
    if amount <= 0 || payees.is_empty() {
        return Ok(());
    }
    let mut floor_total: i128 = 0;
    for (_, bps) in payees.iter() {
        floor_total = floor_total
            .checked_add(mul_bps(amount, bps))
            .ok_or(EscrowError::ArithmeticOverflow)?;
    }
    let remainder = amount
        .checked_sub(floor_total)
        .ok_or(EscrowError::ArithmeticOverflow)?;
    let mut is_lead = true;
    for (payee, bps) in payees.iter() {
        let mut share = mul_bps(amount, bps);
        if is_lead {
            share = share
                .checked_add(remainder)
                .ok_or(EscrowError::ArithmeticOverflow)?;
            is_lead = false;
        }
        transfer_payout(env, token_addr, &payee, share)?;
    }
    Ok(())
}

/// Pays a freelancer-side `amount` to the configured team split, or to the
/// freelancer's payout address (see `payee`) when no split is configured.
///
/// The escrow's snapshotted protocol fee (`get_escrow_fee`) is deducted first
/// (rounded down) and sent to the treasury; the net goes to the freelancer
/// side. Returns the fee charged.
fn pay_out(env: &Env, c: &EscrowContract, amount: i128) -> Result<i128, EscrowError> {
    let fee = fee_for(env, c, amount);
    pay_out_with_fee(env, c, amount, fee)?;
    Ok(fee)
}

/// Protocol fee due on a freelancer-side payout of `amount` for escrow `c`
/// (0 without a snapshotted rate or a configured treasury).
fn fee_for(env: &Env, c: &EscrowContract, amount: i128) -> i128 {
    let bps = escrow_fee(env, c.id);
    if amount <= 0 || bps == 0 || !env.storage().instance().has(&DataKey::Treasury) {
        return 0;
    }
    mul_bps(amount, bps)
}

/// Sends `fee` to the treasury and `amount - fee` to the freelancer side.
fn pay_out_with_fee(env: &Env, c: &EscrowContract, amount: i128, fee: i128) -> Result<(), EscrowError> {
    if amount <= 0 {
        return Ok(());
    }
    if fee > 0 {
        let treasury: Address = env
            .storage()
            .instance()
            .get(&DataKey::Treasury)
            .ok_or(EscrowError::NotInitialized)?;
        transfer_payout(env, &c.token, &treasury, fee)?;
    }
    let net = amount
        .checked_sub(fee)
        .ok_or(EscrowError::ArithmeticOverflow)?;
    let payees = team_split(env, c.id);
    if payees.is_empty() {
        transfer_payout(env, &c.token, &payee(env, c), net)?;
    } else {
        distribute(env, &c.token, &payees, net)?;
    }
    Ok(())
}

fn escrow_fee(env: &Env, id: u64) -> u32 {
    env.storage()
        .persistent()
        .get(&DataKey::EscrowFee(id))
        .unwrap_or(0)
}

/// Shared builder for escrow creation paths. All new escrows require freelancer
/// acceptance before deposits; with `fund_now`, both parties authorize and the
/// escrow is written once, already `Funded` and accepted.
fn build_escrow(
    env: Env,
    client: Address,
    freelancer: Address,
    token: Address,
    milestone_amounts: Vec<i128>,
    fund_now: bool,
    review_window_secs: u64,
) -> Result<u64, EscrowError> {
    let admin_addr = admin(&env)?;
    require_not_paused(&env, PAUSE_CREATE)?;
    client.require_auth();

    // Validation order: parties -> milestones -> amounts.
    // ---- Parties ----
    let contract_addr = env.current_contract_address();
    if client == contract_addr
        || freelancer == contract_addr
        || token == contract_addr
        || client == freelancer
    {
        return Err(EscrowError::InvalidParties);
    }
    if client == admin_addr || freelancer == admin_addr {
        return Err(EscrowError::AdminCannotBeParty);
    }
    // ---- Token allowlist (only when enforcement is enabled) ----
    if env
        .storage()
        .instance()
        .get::<_, bool>(&DataKey::AllowlistEnabled)
        .unwrap_or(false)
        && !env
            .storage()
            .persistent()
            .get::<_, bool>(&DataKey::AllowedToken(token.clone()))
            .unwrap_or(false)
    {
        return Err(EscrowError::InvalidParties);
    }

    // ---- Open-escrow cap (per client; checked before anything is written) ----
    require_open_escrow_slot(&env, &client)?;

    // ---- Milestones ----
    let n = milestone_amounts.len();
    if n == 0 || n > MAX_MILESTONES {
        return Err(EscrowError::InvalidMilestones);
    }

    // ---- Amounts ----
    let total = checked_milestone_total(&milestone_amounts)?;
    if total > MAX_ESCROW_TOTAL {
        return Err(EscrowError::InvalidAmount);
    }
    let mut milestones = Vec::new(&env);
    for amount in milestone_amounts.iter() {
        milestones.push_back(Milestone {
            amount,
            released: false,
        });
    }
    let id: u64 = env.storage().instance().get(&DataKey::NextId).unwrap_or(1);
    let next = id.checked_add(1).ok_or(EscrowError::ArithmeticOverflow)?;
    env.storage().instance().set(&DataKey::NextId, &next);
    bump_instance(&env);
    let fund_by = env
        .ledger()
        .timestamp()
        .checked_add(FUNDING_WINDOW_SECS)
        .ok_or(EscrowError::ArithmeticOverflow)?;
    let fund_key = DataKey::FundBy(id);
    env.storage().persistent().set(&fund_key, &fund_by);
    env.storage()
        .persistent()
        .extend_ttl(&fund_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
    let acceptance_required_key = DataKey::AcceptanceRequired(id);
    env.storage()
        .persistent()
        .set(&acceptance_required_key, &true);
    env.storage().persistent().extend_ttl(
        &acceptance_required_key,
        PERSISTENT_TTL_THRESHOLD,
        PERSISTENT_TTL_EXTEND,
    );
    if fund_now {
        freelancer.require_auth();
        let accepted_key = DataKey::Accepted(id);
        env.storage().persistent().set(&accepted_key, &true);
        env.storage().persistent().extend_ttl(
            &accepted_key,
            PERSISTENT_TTL_THRESHOLD,
            PERSISTENT_TTL_EXTEND,
        );
    }
    // Snapshot the protocol fee so later fee changes never apply to this escrow.
    let fee_bps: u32 = env.storage().instance().get(&DataKey::FeeBps).unwrap_or(0);
    if fee_bps > 0 {
        let fee_key = DataKey::EscrowFee(id);
        env.storage().persistent().set(&fee_key, &fee_bps);
        env.storage()
            .persistent()
            .extend_ttl(&fee_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
    }
    if review_window_secs != DEFAULT_REVIEW_WINDOW_SECS {
        let rw_key = DataKey::ReviewWindow(id);
        env.storage().persistent().set(&rw_key, &review_window_secs);
        env.storage()
            .persistent()
            .extend_ttl(&rw_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
    }
    let mut c = EscrowContract {
        id,
        client: client.clone(),
        freelancer: freelancer.clone(),
        token,
        milestones,
        total_amount: total,
        funded_amount: 0,
        released_amount: 0,
        refunded_amount: 0,
        status: ContractStatus::Created,
        reputation_issued: false,
    };
    if fund_now {
        require_not_paused(&env, PAUSE_DEPOSIT)?;
        transfer_checked(&env, &c.token, &client, &contract_addr, total)?;
        let mut funders: Map<Address, i128> = Map::new(&env);
        funders.set(client.clone(), total);
        let funders_key = DataKey::Funders(id);
        env.storage().persistent().set(&funders_key, &funders);
        env.storage().persistent().extend_ttl(
            &funders_key,
            PERSISTENT_TTL_THRESHOLD,
            PERSISTENT_TTL_EXTEND,
        );
        c.funded_amount = total;
        transition(&mut c, ContractStatus::Funded)?;
        add_liability(&env, &c.token, total)?;
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &c.token);
    }
    save(&env, &c);
    // Creation succeeded: the client now owns exactly one more open escrow.
    bump_open_escrows(&env, &c.client)?;
    append_party_index(&env, &c.client, id, true)?;
    append_party_index(&env, &c.freelancer, id, false)?;
    events::created(&env, &c);
    if fund_now {
        events::accepted(&env, id);
        events::deposit(&env, &c, &client, total);
    }
    Ok(id)
}

/// Validates milestone amounts (each positive and >= `MIN_MILESTONE_AMOUNT`)
/// and returns their checked sum. Shared by creation and change orders.
fn checked_milestone_total(amounts: &Vec<i128>) -> Result<i128, EscrowError> {
    let mut total: i128 = 0;
    for amount in amounts.iter() {
        if amount <= 0 {
            return Err(EscrowError::InvalidAmount);
        }
        if amount < MIN_MILESTONE_AMOUNT {
            return Err(EscrowError::MilestoneTooSmall);
        }
        total = total.checked_add(amount).ok_or(EscrowError::InvalidAmount)?;
    }
    Ok(total)
}

/// Amount already paid on a not-yet-released milestone through `release_partial`.
fn milestone_paid(env: &Env, id: u64, index: u32) -> i128 {
    env.storage()
        .persistent()
        .get(&DataKey::MilestonePaid(id, index))
        .unwrap_or(0)
}

fn set_milestone_paid(env: &Env, id: u64, index: u32, paid: i128) {
    let key = DataKey::MilestonePaid(id, index);
    env.storage().persistent().set(&key, &paid);
    env.storage()
        .persistent()
        .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
}

/// Clears partial-payment tracking once a milestone is fully released.
fn clear_milestone_paid(env: &Env, id: u64, index: u32) {
    env.storage()
        .persistent()
        .remove(&DataKey::MilestonePaid(id, index));
}

fn submitted_at(env: &Env, id: u64, index: u32) -> Option<u64> {
    env.storage()
        .persistent()
        .get(&DataKey::Submitted(id, index))
}

fn clear_submitted(env: &Env, id: u64, index: u32) {
    env.storage()
        .persistent()
        .remove(&DataKey::Submitted(id, index));
}

/// Optional due date (ledger timestamp) agreed for a milestone.
fn milestone_due(env: &Env, id: u64, index: u32) -> Option<u64> {
    env.storage()
        .persistent()
        .get::<_, Vec<u64>>(&DataKey::MilestoneDue(id))?
        .get(index)
}

/// Whether the freelancer acknowledged the escrow's current due dates.
fn milestone_due_acked(env: &Env, id: u64) -> bool {
    env.storage()
        .persistent()
        .get(&DataKey::MilestoneDueAck(id))
        .unwrap_or(false)
}

/// Whether the client already reclaimed this milestone after its due date.
fn is_reclaimed(env: &Env, id: u64, index: u32) -> bool {
    env.storage()
        .persistent()
        .get(&DataKey::MilestoneReclaimed(id, index))
        .unwrap_or(false)
}

fn mark_reclaimed(env: &Env, id: u64, index: u32) {
    let key = DataKey::MilestoneReclaimed(id, index);
    env.storage().persistent().set(&key, &true);
    env.storage()
        .persistent()
        .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
}

/// Open milestone-scoped dispute record `(opener, remaining, bond)` for one
/// milestone, if that milestone is currently locked by a dispute.
fn milestone_dispute(env: &Env, id: u64, index: u32) -> Option<(Address, i128, i128)> {
    env.storage()
        .persistent()
        .get(&DataKey::MilestoneDispute(id, index))
}

fn set_milestone_dispute(
    env: &Env,
    id: u64,
    index: u32,
    opener: Address,
    remaining: i128,
    bond: i128,
) {
    let key = DataKey::MilestoneDispute(id, index);
    env.storage()
        .persistent()
        .set(&key, &(opener, remaining, bond));
    env.storage()
        .persistent()
        .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
}

/// Removes a milestone-scoped dispute record once it has been settled.
fn clear_milestone_dispute(env: &Env, id: u64, index: u32) {
    env.storage()
        .persistent()
        .remove(&DataKey::MilestoneDispute(id, index));
}

/// Fails while a milestone-scoped dispute is open on `index`. The error enum is
/// at the 50-case Soroban limit, so the milestone lock reuses `InvalidStatus`.
fn require_no_milestone_dispute(env: &Env, id: u64, index: u32) -> Result<(), EscrowError> {
    if milestone_dispute(env, id, index).is_some() {
        return Err(EscrowError::InvalidStatus);
    }
    Ok(())
}

/// Unpaid amount still backing submitted (not yet released) milestones. These
/// funds are committed to the freelancer and are never refunded by a cancel.
fn submitted_backing(env: &Env, c: &EscrowContract) -> Result<i128, EscrowError> {
    let mut total: i128 = 0;
    for (i, m) in c.milestones.iter().enumerate() {
        let index = i as u32;
        if !m.released && submitted_at(env, c.id, index).is_some() {
            let remaining = m.amount - milestone_paid(env, c.id, index);
            total = total
                .checked_add(remaining)
                .ok_or(EscrowError::ArithmeticOverflow)?;
        }
    }
    Ok(total)
}

/// Funds backing milestones that must stay in escrow after a cancel or an
/// emergency exit: every unreleased milestone that the freelancer submitted or
/// that is locked by an open milestone-scoped dispute. A milestone that is both
/// submitted and disputed is counted once.
fn locked_backing(env: &Env, c: &EscrowContract) -> Result<i128, EscrowError> {
    let mut total: i128 = 0;
    for (i, m) in c.milestones.iter().enumerate() {
        let index = i as u32;
        if m.released {
            continue;
        }
        let locked = submitted_at(env, c.id, index).is_some()
            || milestone_dispute(env, c.id, index).is_some();
        if locked {
            let remaining = m.amount - milestone_paid(env, c.id, index);
            total = total
                .checked_add(remaining)
                .ok_or(EscrowError::ArithmeticOverflow)?;
        }
    }
    Ok(total)
}

fn review_window(env: &Env, id: u64) -> u64 {
    env.storage()
        .persistent()
        .get(&DataKey::ReviewWindow(id))
        .unwrap_or(DEFAULT_REVIEW_WINDOW_SECS)
}

fn clear_settlement(env: &Env, id: u64) {
    env.storage().persistent().remove(&DataKey::Settlement(id));
}

fn index_count_key(party: &Address, is_client: bool) -> DataKey {
    if is_client {
        DataKey::ClientEscrows(party.clone())
    } else {
        DataKey::FreelancerEscrows(party.clone())
    }
}

fn index_page_key(party: &Address, page: u32, is_client: bool) -> DataKey {
    if is_client {
        DataKey::ClientPage(party.clone(), page)
    } else {
        DataKey::FreelancerPage(party.clone(), page)
    }
}

/// Append `id` to a party's escrow index, splitting the index into fixed-size
/// pages so no single persistent entry grows without bound.
fn append_party_index(
    env: &Env,
    party: &Address,
    id: u64,
    is_client: bool,
) -> Result<(), EscrowError> {
    let count_key = index_count_key(party, is_client);
    let count: u32 = env.storage().persistent().get(&count_key).unwrap_or(0);
    let next_count = count
        .checked_add(1)
        .ok_or(EscrowError::ArithmeticOverflow)?;

    let page_index = count / ESCROW_INDEX_PAGE_SIZE;
    let page_key = index_page_key(party, page_index, is_client);
    let mut page: Vec<u64> = env
        .storage()
        .persistent()
        .get(&page_key)
        .unwrap_or_else(|| Vec::new(env));
    page.push_back(id);
    env.storage().persistent().set(&page_key, &page);
    env.storage().persistent().extend_ttl(
        &page_key,
        PERSISTENT_TTL_THRESHOLD,
        PERSISTENT_TTL_EXTEND,
    );

    env.storage().persistent().set(&count_key, &next_count);
    env.storage().persistent().extend_ttl(
        &count_key,
        PERSISTENT_TTL_THRESHOLD,
        PERSISTENT_TTL_EXTEND,
    );
    Ok(())
}

fn party_index_count(env: &Env, party: &Address, is_client: bool) -> u32 {
    env.storage()
        .persistent()
        .get(&index_count_key(party, is_client))
        .unwrap_or(0)
}

/// Read `limit` escrow ids starting at `start`, in creation order. `limit` is
/// clamped to [`ESCROW_INDEX_PAGE_SIZE`]; an out-of-range start or a zero limit
/// returns an empty vector.
fn read_party_index(
    env: &Env,
    party: &Address,
    start: u32,
    limit: u32,
    is_client: bool,
) -> Vec<u64> {
    let mut ids = Vec::new(env);
    let count = party_index_count(env, party, is_client);
    if limit == 0 || start >= count {
        return ids;
    }

    let end = start
        .saturating_add(core::cmp::min(limit, ESCROW_INDEX_PAGE_SIZE))
        .min(count);
    let mut cursor = start;
    while cursor < end {
        let page_index = cursor / ESCROW_INDEX_PAGE_SIZE;
        let page_start = page_index * ESCROW_INDEX_PAGE_SIZE;
        let page_key = index_page_key(party, page_index, is_client);
        let page: Vec<u64> = env
            .storage()
            .persistent()
            .get(&page_key)
            .unwrap_or_else(|| Vec::new(env));

        let first = cursor - page_start;
        let last = core::cmp::min(end - page_start, ESCROW_INDEX_PAGE_SIZE);
        let mut i = first;
        while i < last {
            if let Some(id) = page.get(i) {
                ids.push_back(id);
            }
            i += 1;
        }
        cursor = page_start + last;
    }
    ids
}

fn load_stream(env: &Env, id: u64) -> Option<Stream> {
    env.storage().persistent().get(&DataKey::Stream(id))
}

fn is_stream(env: &Env, id: u64) -> bool {
    env.storage().persistent().has(&DataKey::Stream(id))
}

fn save_stream(env: &Env, id: u64, stream: &Stream) {
    let key = DataKey::Stream(id);
    env.storage().persistent().set(&key, stream);
    env.storage()
        .persistent()
        .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
}

/// Linearly vested part of `amount` at time `at` for a `start..end` schedule:
/// `amount * (clamp(at, start, end) - start) / (end - start)`, rounded down and
/// computed in 256-bit arithmetic so it never overflows.
pub fn vested_at(env: &Env, amount: i128, start: u64, end: u64, at: u64) -> i128 {
    if amount <= 0 || end <= start || at <= start {
        return 0;
    }
    if at >= end {
        return amount;
    }
    let elapsed = soroban_sdk::I256::from_i128(env, (at - start) as i128);
    let duration = soroban_sdk::I256::from_i128(env, (end - start) as i128);
    soroban_sdk::I256::from_i128(env, amount)
        .mul(&elapsed)
        .div(&duration)
        .to_i128()
        .unwrap_or(amount)
        .clamp(0, amount)
}

fn stream_vested(env: &Env, c: &EscrowContract, stream: &Stream) -> i128 {
    let at = stream.stopped_at.unwrap_or_else(|| env.ledger().timestamp());
    let cliff = env
        .storage()
        .persistent()
        .get(&DataKey::StreamCliff(c.id))
        .unwrap_or(stream.start);
    if at < cliff {
        return 0;
    }
    vested_at(env, c.total_amount, stream.start, stream.end, at)
}

/// Validates amended milestone amounts against the escrow: same count,
/// released and reclaimed milestones unchanged, unreleased ones >=
/// `MIN_MILESTONE_AMOUNT` and >= what was already paid on them. Reclaimed
/// milestones contribute only their paid amount because reclaim_overdue has
/// already removed their unpaid portion from `total_amount`.
fn check_amendment(env: &Env, c: &EscrowContract, new_amounts: &Vec<i128>) -> Result<i128, EscrowError> {
    if new_amounts.len() != c.milestones.len() {
        return Err(EscrowError::InvalidMilestones);
    }
    let mut total: i128 = 0;
    for (i, m) in c.milestones.iter().enumerate() {
        let index = i as u32;
        let amount = new_amounts.get(index).unwrap();
        if m.released || is_reclaimed(env, c.id, index) {
            if amount != m.amount {
                return Err(EscrowError::MilestoneAlreadyReleased);
            }
            let counted_amount = if is_reclaimed(env, c.id, index) {
                milestone_paid(env, c.id, index)
            } else {
                amount
            };
            total = total
                .checked_add(counted_amount)
                .ok_or(EscrowError::ArithmeticOverflow)?;
            continue;
        } else {
            if amount <= 0 {
                return Err(EscrowError::InvalidAmount);
            }
            if amount < MIN_MILESTONE_AMOUNT {
                return Err(EscrowError::MilestoneTooSmall);
            }
            if amount < milestone_paid(env, c.id, index) {
                return Err(EscrowError::InvalidAmount);
            }
        }
        total = total
            .checked_add(amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
    }
    if total > MAX_ESCROW_TOTAL {
        return Err(EscrowError::InvalidAmount);
    }
    Ok(total)
}

fn is_sequential(env: &Env, id: u64) -> bool {
    env.storage()
        .persistent()
        .get(&DataKey::Sequential(id))
        .unwrap_or(false)
}

fn first_unreleased(env: &Env, c: &EscrowContract) -> Option<u32> {
    c.milestones
        .iter()
        .enumerate()
        .find(|(i, m)| !m.released && !is_reclaimed(env, c.id, *i as u32))
        .map(|(i, _)| i as u32)
}

/// Overflow-safe `round(sum * 100 / total)`; `None` when `total <= 0`.
pub fn reputation_score(sum: i128, total: i128) -> Option<u32> {
    if total <= 0 || sum < 0 {
        return None;
    }
    let whole = sum / total;
    let rem = sum % total;
    // rem < total, so rem * 100 only overflows for totals near i128::MAX / 100.
    let frac = match rem.checked_mul(100) {
        Some(scaled) => {
            let q = scaled / total;
            let r = scaled % total;
            // round half up without computing total / 2 + r overflow
            if r >= total - r {
                q + 1
            } else {
                q
            }
        }
        None => rem / (total / 100),
    };
    let score = whole.checked_mul(100)?.checked_add(frac)?;
    u32::try_from(score).ok()
}

/// Dispute bond for an escrow: `max(DISPUTE_BOND_MIN, total * DISPUTE_BOND_BPS / 10_000)`.
pub fn dispute_bond(total_amount: i128) -> i128 {
    DISPUTE_BOND_MIN.max(mul_bps(total_amount, DISPUTE_BOND_BPS as u32))
}

/// Overflow-free `floor(amount * bps / D)` for `amount >= 0`, `0 <= bps <= D`
/// (`D = BPS_DENOMINATOR = 10_000`).
///
/// Write `amount = q * D + r` with `q = amount / D` and `0 <= r < D`. Then
/// `amount * bps / D = q * bps + r * bps / D`, and since `q * bps` is an
/// integer, `floor(amount * bps / D) = q * bps + floor(r * bps / D)`.
/// Neither term overflows: `q * bps <= q * D <= amount`, and
/// `r * bps < D * D = 10^8`.
pub fn mul_bps(amount: i128, bps: u32) -> i128 {
    let d = BPS_DENOMINATOR;
    let bps = bps as i128;
    (amount / d) * bps + ((amount % d) * bps) / d
}

/// Splits a disputed escrow: `freelancer_bps` (0..=10000) of its distributable
/// amount goes to the freelancer side, and the rest of the held balance is
/// refunded to the client. For streams, distributable value is vested but
/// unwithdrawn. Shared by `resolve_dispute` and the arbiter panel (`vote_resolution`).
///
/// The dispute bond is settled separately and is never part of `held`:
/// `bond_to_opener = Some(true)` returns it to the opener, `Some(false)` sends it
/// to the counterparty, and `None` (panel settlement) returns it to the opener
/// only when the split favours the opener (freelancer opener with
/// `freelancer_bps >= DISPUTE_WIN_THRESHOLD_BPS`, or client opener below it).
fn settle(
    env: &Env,
    mut c: EscrowContract,
    freelancer_bps: u32,
    bond_to_opener: Option<bool>,
    record_outcomes: bool,
) -> Result<(), EscrowError> {
    let held = c
        .funded_amount
        .checked_sub(c.released_amount)
        .ok_or(EscrowError::ArithmeticOverflow)?;
    let distributable = if let Some(stream) = load_stream(env, c.id) {
        stream_vested(env, &c, &stream)
            .checked_sub(stream.withdrawn)
            .ok_or(EscrowError::ArithmeticOverflow)?
            .max(0)
            .min(held)
    } else {
        held
    };
    let to_freelancer = mul_bps(distributable, freelancer_bps);
    let to_client = held
        .checked_sub(to_freelancer)
        .ok_or(EscrowError::ArithmeticOverflow)?;
    pay_out(env, &c, to_freelancer)?;
    refund_funders(env, &c, to_client)?;
    c.released_amount = c
        .released_amount
        .checked_add(to_freelancer)
        .ok_or(EscrowError::ArithmeticOverflow)?;
    c.refunded_amount = to_client;
    c.funded_amount = c.released_amount;
    transition(&mut c, ContractStatus::Resolved)?;
    record_closed_at(env, &c);
    sub_liability(env, &c.token, held)?;
    #[cfg(any(test, debug_assertions))]
    assert_solvent(env, &c.token);
    save(env, &c);

    // Settle the dispute bond outside the held split.
    let bond_key = DataKey::DisputeBond(c.id);
    let bond_record: Option<(Address, i128)> = env.storage().persistent().get(&bond_key);
    let mut bond_recipient: Option<Address> = None;
    let mut bond: i128 = 0;
    if let Some((opener, amount)) = bond_record {
        env.storage().persistent().remove(&bond_key);
        let opener_is_freelancer = opener == c.freelancer;
        let to_opener = bond_to_opener.unwrap_or(if opener_is_freelancer {
            freelancer_bps >= DISPUTE_WIN_THRESHOLD_BPS
        } else {
            freelancer_bps < DISPUTE_WIN_THRESHOLD_BPS
        });
        let recipient = if to_opener {
            opener
        } else if opener_is_freelancer {
            c.client.clone()
        } else {
            c.freelancer.clone()
        };
        transfer_payout(env, &c.token, &recipient, amount)?;
        sub_liability(env, &c.token, amount)?;
        #[cfg(any(test, debug_assertions))]
        assert_solvent(env, &c.token);
        bond = amount;
        bond_recipient = Some(recipient);
    }

    // The dispute is over: drop its open timestamp and evidence alongside the bond.
    env.storage()
        .persistent()
        .remove(&DataKey::DisputeOpenedAt(c.id));
    env.storage().persistent().remove(&DataKey::Evidence(c.id));

    // Record dispute outcomes for both parties unless this is the timeout exit,
    // which no resolver adjudicated.
    if record_outcomes {
        record_dispute_outcomes(env, &c, freelancer_bps)?;
    }

    events::resolved(env, &c, to_freelancer, to_client, bond_recipient, bond);
    events::publish_escrow_settled_v2(
        env,
        c.id,
        &EscrowSettledV2 {
            contract_id: c.id,
            to_freelancer,
            to_client,
            status: c.status,
        },
    );
    Ok(())
}

/// Increments the win/loss dispute counters for both parties of `c`. A split at
/// or above `DISPUTE_WIN_THRESHOLD_BPS` counts as a freelancer win (and a client
/// loss), anything below as the reverse.
fn record_dispute_outcomes(
    env: &Env,
    c: &EscrowContract,
    freelancer_bps: u32,
) -> Result<(), EscrowError> {
    let freelancer_key = DataKey::Outcomes(c.freelancer.clone());
    let mut freelancer_outcomes: Outcomes = env
        .storage()
        .persistent()
        .get(&freelancer_key)
        .unwrap_or_default();

    let client_key = DataKey::Outcomes(c.client.clone());
    let mut client_outcomes: Outcomes = env
        .storage()
        .persistent()
        .get(&client_key)
        .unwrap_or_default();

    if freelancer_bps >= DISPUTE_WIN_THRESHOLD_BPS {
        freelancer_outcomes.disputes_won = freelancer_outcomes
            .disputes_won
            .checked_add(1)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        client_outcomes.disputes_lost = client_outcomes
            .disputes_lost
            .checked_add(1)
            .ok_or(EscrowError::ArithmeticOverflow)?;
    } else {
        freelancer_outcomes.disputes_lost = freelancer_outcomes
            .disputes_lost
            .checked_add(1)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        client_outcomes.disputes_won = client_outcomes
            .disputes_won
            .checked_add(1)
            .ok_or(EscrowError::ArithmeticOverflow)?;
    }

    env.storage()
        .persistent()
        .set(&freelancer_key, &freelancer_outcomes);
    env.storage().persistent().extend_ttl(
        &freelancer_key,
        PERSISTENT_TTL_THRESHOLD,
        PERSISTENT_TTL_EXTEND,
    );

    env.storage()
        .persistent()
        .set(&client_key, &client_outcomes);
    env.storage().persistent().extend_ttl(
        &client_key,
        PERSISTENT_TTL_THRESHOLD,
        PERSISTENT_TTL_EXTEND,
    );
    Ok(())
}

/// Shared deposit logic: auth the funder, validate status/amount/overfunding,
/// transfer tokens, track the funder's contribution, update the liability
/// ledger, save, and emit `("deposit", id) -> (funder, amount)`.
fn apply_deposit(
    env: &Env,
    c: &mut EscrowContract,
    funder: &Address,
    amount: i128,
) -> Result<(), EscrowError> {
    funder.require_auth();
    if c.status != ContractStatus::Created {
        return Err(EscrowError::InvalidStatus);
    }
    if env
        .storage()
        .persistent()
        .get::<_, bool>(&DataKey::AcceptanceRequired(c.id))
        .unwrap_or(false)
        && !env
            .storage()
            .persistent()
            .get::<_, bool>(&DataKey::Accepted(c.id))
            .unwrap_or(false)
    {
        return Err(EscrowError::InvalidStatus);
    }
    // Escrows created before funding deadlines existed have no `FundBy` entry.
    if let Some(fund_by) = env
        .storage()
        .persistent()
        .get::<_, u64>(&DataKey::FundBy(c.id))
    {
        if env.ledger().timestamp() > fund_by {
            return Err(EscrowError::FundingExpired);
        }
    }
    if amount <= 0 {
        return Err(EscrowError::InvalidAmount);
    }
    let new_funded = c
        .funded_amount
        .checked_add(amount)
        .ok_or(EscrowError::InvalidAmount)?;
    if new_funded > c.total_amount {
        return Err(EscrowError::OverFunded);
    }
    let key = DataKey::Funders(c.id);
    let mut funders: Map<Address, i128> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or_else(|| Map::new(env));
    let prev = funders.get(funder.clone());
    if prev.is_none() && funders.len() >= MAX_FUNDERS {
        return Err(EscrowError::TooManyFunders);
    }
    let contribution = prev
        .unwrap_or(0)
        .checked_add(amount)
        .ok_or(EscrowError::ArithmeticOverflow)?;
    funders.set(funder.clone(), contribution);
    transfer_checked(env, &c.token, funder, &env.current_contract_address(), amount)?;
    env.storage().persistent().set(&key, &funders);
    env.storage()
        .persistent()
        .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
    c.funded_amount = new_funded;
    if c.funded_amount == c.total_amount {
        transition(c, ContractStatus::Funded)?;
    }
    // A deposit changes the held balance: drop any outstanding settlement proposal.
    clear_settlement(env, c.id);
    add_liability(env, &c.token, amount)?;
    #[cfg(any(test, debug_assertions))]
    assert_solvent(env, &c.token);
    save(env, c);
    events::deposit(env, c, funder, amount);
    Ok(())
}

/// Distributes `refund` pro-rata to funders by contribution. The rounding
/// remainder goes to the largest funder so the sum distributed equals `refund`
/// exactly (no dust is lost). Escrows without a funder record (funded before
/// sponsor tracking existed) refund the client, as before.
fn refund_funders(env: &Env, c: &EscrowContract, refund: i128) -> Result<(), EscrowError> {
    if refund <= 0 {
        return Ok(());
    }
    let funders: Map<Address, i128> = env
        .storage()
        .persistent()
        .get(&DataKey::Funders(c.id))
        .unwrap_or_else(|| Map::new(env));
    let total_funded = c.funded_amount;
    if funders.is_empty() || total_funded <= 0 {
        transfer_payout(env, &c.token, &c.client, refund)?;
        return Ok(());
    }
    let mut remaining = refund;
    let mut largest: Option<Address> = None;
    let mut largest_amt: i128 = -1;
    for (funder, contribution) in funders.iter() {
        let share = contribution
            .checked_mul(refund)
            .ok_or(EscrowError::ArithmeticOverflow)?
            / total_funded;
        if share > 0 {
            transfer_payout(env, &c.token, &funder, share)?;
            remaining = remaining
                .checked_sub(share)
                .ok_or(EscrowError::ArithmeticOverflow)?;
        }
        if contribution > largest_amt {
            largest_amt = contribution;
            largest = Some(funder);
        }
    }
    if remaining > 0 {
        let to = largest.unwrap_or_else(|| c.client.clone());
        transfer_payout(env, &c.token, &to, remaining)?;
    }
    Ok(())
}

/// Refunds `refund` to the escrow's funders pro-rata and reduces their recorded
/// contributions by the same amounts, so later partial refunds stay proportional
/// to the remaining funded balance. Like `refund_funders`, the rounding
/// remainder goes to the largest funder.
fn refund_funders_shrink(
    env: &Env,
    c: &EscrowContract,
    refund: i128,
) -> Result<(), EscrowError> {
    if refund <= 0 {
        return Ok(());
    }
    let key = DataKey::Funders(c.id);
    let funders: Map<Address, i128> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or_else(|| Map::new(env));
    let total_funded = c.funded_amount;
    if funders.is_empty() || total_funded <= 0 {
        transfer_payout(env, &c.token, &c.client, refund)?;
        return Ok(());
    }
    let mut remaining = refund;
    let mut largest: Option<Address> = None;
    let mut largest_amt: i128 = -1;
    let mut left: Map<Address, i128> = Map::new(env);
    for (funder, contribution) in funders.iter() {
        let share = contribution
            .checked_mul(refund)
            .ok_or(EscrowError::ArithmeticOverflow)?
            / total_funded;
        if share > 0 {
            transfer_payout(env, &c.token, &funder, share)?;
            remaining = remaining
                .checked_sub(share)
                .ok_or(EscrowError::ArithmeticOverflow)?;
        }
        let kept = contribution
            .checked_sub(share)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        left.set(funder.clone(), kept);
        if contribution > largest_amt {
            largest_amt = contribution;
            largest = Some(funder);
        }
    }
    if remaining > 0 {
        let to = largest.clone().unwrap_or_else(|| c.client.clone());
        transfer_payout(env, &c.token, &to, remaining)?;
        if let Some(funder) = largest {
            let kept = left.get(funder.clone()).unwrap_or(0);
            left.set(funder, kept.saturating_sub(remaining).max(0));
        }
    }
    env.storage().persistent().set(&key, &left);
    env.storage()
        .persistent()
        .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
    Ok(())
}

pub fn transition(c: &mut EscrowContract, to: ContractStatus) -> Result<(), EscrowError> {
    use ContractStatus::*;
    let allowed = match (c.status, to) {
        (Created, Funded) => true,
        (Created, Completed) => true,
        (Funded, Completed) => true,
        (Created, Disputed) => true,
        (Funded, Disputed) => true,
        (Disputed, Resolved) => true,
        (Created, Cancelled) => true,
        (Funded, Cancelled) => true,
        _ => false,
    };
    if !allowed {
        return Err(EscrowError::InvalidTransition);
    }
    c.status = to;
    Ok(())
}

/// Asserts core escrow lifecycle invariants (test + debug only).
pub fn check_invariants(c: &EscrowContract) {
    // 0 <= released <= funded <= total
    assert!(c.released_amount >= 0, "released_amount must be non-negative");
    assert!(
        c.released_amount <= c.funded_amount,
        "released_amount must be <= funded_amount"
    );
    assert!(
        c.funded_amount <= c.total_amount,
        "funded_amount must be <= total_amount"
    );

    // status == Completed <=> all milestones released
    let all_released = c.milestones.iter().all(|x| x.released);
    assert_eq!(
        c.status == ContractStatus::Completed,
        all_released,
        "status == Completed iff all milestones released"
    );

    // terminal states hold funded == released
    if matches!(
        c.status,
        ContractStatus::Completed | ContractStatus::Resolved | ContractStatus::Cancelled
    ) {
        assert_eq!(
            c.funded_amount, c.released_amount,
            "terminal state holds funded_amount == released_amount"
        );
    }
}

#[contractimpl]
impl Escrow {
    /// Atomically sets the admin at deploy time so no third party can front-run
    /// initialization.
    pub fn __constructor(env: Env, admin: Address) {
        env.storage().instance().set(&DataKey::Admin, &admin);
        env.storage().instance().set(&DataKey::Paused, &false);
        env.storage().instance().set(&DataKey::NextId, &1u64);
        bump_instance(&env);
        events::init(&env, &admin);
    }

    /// Legacy one-time setup kept in the ABI for compatibility. Returns
    /// `AlreadyInitialized` whenever an admin is already set (always true after
    /// `__constructor`).
    pub fn initialize(env: Env, admin: Address) -> Result<(), EscrowError> {
        if env.storage().instance().has(&DataKey::Admin) {
            return Err(EscrowError::AlreadyInitialized);
        }
        admin.require_auth();
        env.storage().instance().set(&DataKey::Admin, &admin);
        env.storage().instance().set(&DataKey::Paused, &false);
        env.storage().instance().set(&DataKey::NextId, &1u64);
        bump_instance(&env);
        events::init(&env, &admin);
        Ok(())
    }

    /// On-chain code version: `1` until the first executed upgrade, then
    /// incremented by every `execute_upgrade`.
    pub fn version(env: Env) -> u32 {
        env.storage()
            .instance()
            .get::<_, u32>(&DataKey::Version)
            .unwrap_or(1)
    }

    /// Returns the contract administrator's address.
    ///
    /// - **Storage reads:** `DataKey::Admin` (instance storage).
    /// - **Errors:** `EscrowError::NotInitialized` if `initialize` has not been called.
    pub fn get_admin(env: Env) -> Result<Address, EscrowError> {
        admin(&env)
    }

    /// Current admin nominates `new_admin` as successor. Does not move control:
    /// the nominee must call `accept_admin` to complete the rotation.
    ///
    /// Rejects nominating the current admin or the contract itself (which
    /// could never call `accept_admin`) and overwrites any previous pending
    /// nomination. Intentionally callable while paused (key rotation is a
    /// recovery action).
    pub fn propose_admin(env: Env, new_admin: Address) -> Result<(), EscrowError> {
        let current = require_admin(&env)?;
        if new_admin == current || new_admin == env.current_contract_address() {
            return Err(EscrowError::InvalidAdmin);
        }
        env.storage()
            .instance()
            .set(&DataKey::PendingAdmin, &new_admin);
        bump_instance(&env);
        events::admin_proposed(&env, &current, &new_admin);
        Ok(())
    }

    /// The pending nominee accepts control, moving the admin role to it.
    /// Requires the nominee's own auth; fails if there is no pending nomination.
    ///
    /// Intentionally callable while paused (key rotation is a recovery action).
    pub fn accept_admin(env: Env) -> Result<(), EscrowError> {
        let pending: Address = env
            .storage()
            .instance()
            .get(&DataKey::PendingAdmin)
            .ok_or(EscrowError::NoPendingAdmin)?;
        pending.require_auth();
        let old = admin(&env)?;
        env.storage().instance().set(&DataKey::Admin, &pending);
        env.storage().instance().remove(&DataKey::PendingAdmin);
        bump_instance(&env);
        events::admin_accepted(&env, &old, &pending);
        Ok(())
    }

    /// Current admin cancels a pending nomination. Fails if none is pending.
    ///
    /// Intentionally callable while paused (key rotation is a recovery action).
    pub fn cancel_admin_proposal(env: Env) -> Result<(), EscrowError> {
        require_admin(&env)?;
        let pending: Address = env
            .storage()
            .instance()
            .get(&DataKey::PendingAdmin)
            .ok_or(EscrowError::NoPendingAdmin)?;
        env.storage().instance().remove(&DataKey::PendingAdmin);
        bump_instance(&env);
        events::admin_cancelled(&env, &pending);
        Ok(())
    }

    /// Pending admin nominee, if any.
    pub fn get_pending_admin(env: Env) -> Option<Address> {
        env.storage().instance().get(&DataKey::PendingAdmin)
    }

    /// Circuit breaker. Caller must be the admin or hold the `Pauser` role.
    pub fn set_paused(env: Env, caller: Address, paused: bool) -> Result<(), EscrowError> {
        caller.require_auth();
        if !holds_role(&env, Role::Pauser, &caller) {
            return Err(EscrowError::Unauthorized);
        }
        // `true` pauses every category (`PAUSE_ALL`), `false` clears all flags.
        // The emergency-exit clock starts on unpaused -> paused and resets on unpause.
        write_pause_flags(&env, if paused { PAUSE_ALL } else { 0 });
        bump_instance(&env);
        events::paused(&env, paused);
        Ok(())
    }

    /// Granular circuit breaker: pause only the given operation categories
    /// (`PAUSE_CREATE | PAUSE_DEPOSIT | PAUSE_RELEASE | PAUSE_DISPUTE |
    /// PAUSE_CANCEL | PAUSE_REPUTATION`), e.g. stop new inflows while users can
    /// still exit. Caller must be the admin or hold `Pauser`; bits outside
    /// `PAUSE_ALL` return `InvalidAmount`. Emits `("pause",) -> flags`.
    pub fn set_pause_flags(env: Env, caller: Address, flags: u32) -> Result<(), EscrowError> {
        caller.require_auth();
        if !holds_role(&env, Role::Pauser, &caller) {
            return Err(EscrowError::Unauthorized);
        }
        if flags & !PAUSE_ALL != 0 {
            return Err(EscrowError::InvalidAmount);
        }
        write_pause_flags(&env, flags);
        bump_instance(&env);
        events::pause_flags(&env, flags);
        Ok(())
    }

    /// Admin sets the protocol fee (`fee_bps <= MAX_FEE_BPS`, else `FeeTooHigh`)
    /// and its treasury immediately **only** when the fee is not increasing
    /// (`fee_bps <= current_fee_bps`). Fee increases must go through the
    /// timelocked `schedule_fee_change` -> `execute_fee_change` flow; attempting
    /// to increase the fee directly returns `UpgradeNotReady`.
    /// New escrows snapshot the rate at creation; existing escrows keep theirs.
    /// Emits `("fee_set",) -> (fee_bps, treasury)`.
    pub fn set_fee(env: Env, fee_bps: u32, treasury: Address) -> Result<(), EscrowError> {
        require_admin(&env)?;
        if fee_bps > MAX_FEE_BPS {
            return Err(EscrowError::FeeTooHigh);
        }
        if treasury == env.current_contract_address() {
            return Err(EscrowError::InvalidParties);
        }
        let current_fee: u32 = env.storage().instance().get(&DataKey::FeeBps).unwrap_or(0);
        if fee_bps > current_fee {
            return Err(EscrowError::UpgradeNotReady);
        }
        env.storage().instance().set(&DataKey::FeeBps, &fee_bps);
        env.storage().instance().set(&DataKey::Treasury, &treasury);
        bump_instance(&env);
        events::fee_set(&env, fee_bps, &treasury);
        Ok(())
    }

    /// Admin schedules a protocol fee and treasury change. The scheduled change
    /// can only be executed after `PARAM_DELAY_SECS` (48 h) have elapsed, giving
    /// users time to react before a fee increase takes effect.
    ///
    /// Calling `schedule_fee_change` again while one is pending resets the timer.
    ///
    /// Event: `("fee_sched",) -> (fee_bps, treasury, eta)`
    pub fn schedule_fee_change(
        env: Env,
        fee_bps: u32,
        treasury: Address,
    ) -> Result<(), EscrowError> {
        require_admin(&env)?;
        if fee_bps > MAX_FEE_BPS {
            return Err(EscrowError::FeeTooHigh);
        }
        if treasury == env.current_contract_address() {
            return Err(EscrowError::InvalidParties);
        }
        let now = env.ledger().timestamp();
        let eta = now
            .checked_add(PARAM_DELAY_SECS)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let pending = PendingFeeChange {
            fee_bps,
            treasury: treasury.clone(),
            eta,
        };
        env.storage()
            .instance()
            .set(&DataKey::PendingFeeChange, &pending);
        bump_instance(&env);
        events::fee_scheduled(&env, fee_bps, &treasury, eta);
        Ok(())
    }

    /// Admin cancels a scheduled protocol fee change before it executes.
    ///
    /// Fails with `NoPendingUpgrade` if no fee change is pending.
    ///
    /// Event: `("fee_cncl",) -> (fee_bps, treasury)`
    pub fn cancel_fee_change(env: Env) -> Result<(), EscrowError> {
        require_admin(&env)?;
        let pending: PendingFeeChange = env
            .storage()
            .instance()
            .get(&DataKey::PendingFeeChange)
            .ok_or(EscrowError::NoPendingUpgrade)?;
        env.storage().instance().remove(&DataKey::PendingFeeChange);
        bump_instance(&env);
        events::fee_cancelled(&env, pending.fee_bps, &pending.treasury);
        Ok(())
    }

    /// Admin executes a previously scheduled protocol fee change after
    /// `PARAM_DELAY_SECS` have elapsed.
    ///
    /// Fails with:
    /// - `NoPendingUpgrade` — no fee change is pending.
    /// - `UpgradeNotReady`  — `PARAM_DELAY_SECS` have not yet elapsed.
    ///
    /// Existing escrows keep their snapshotted fee; new escrows use the new rate.
    ///
    /// Event: `("fee_exec",) -> (fee_bps, treasury)`
    pub fn execute_fee_change(env: Env) -> Result<(), EscrowError> {
        require_admin(&env)?;
        let pending: PendingFeeChange = env
            .storage()
            .instance()
            .get(&DataKey::PendingFeeChange)
            .ok_or(EscrowError::NoPendingUpgrade)?;
        let now = env.ledger().timestamp();
        if now < pending.eta {
            return Err(EscrowError::UpgradeNotReady);
        }
        env.storage().instance().remove(&DataKey::PendingFeeChange);
        env.storage()
            .instance()
            .set(&DataKey::FeeBps, &pending.fee_bps);
        env.storage()
            .instance()
            .set(&DataKey::Treasury, &pending.treasury);
        bump_instance(&env);
        events::fee_executed(&env, pending.fee_bps, &pending.treasury);
        Ok(())
    }

    /// Returns the currently scheduled fee change, or `None` if none is pending.
    pub fn get_pending_fee_change(env: Env) -> Option<PendingFeeChange> {
        env.storage().instance().get(&DataKey::PendingFeeChange)
    }

    /// Current `(fee_bps, treasury)`; `(0, None)` by default.
    pub fn get_fee_config(env: Env) -> (u32, Option<Address>) {
        (
            env.storage().instance().get(&DataKey::FeeBps).unwrap_or(0),
            env.storage().instance().get(&DataKey::Treasury),
        )
    }

    /// Fee rate (bps) snapshotted for escrow `id` at creation (0 if none).
    pub fn get_escrow_fee(env: Env, id: u64) -> u32 {
        escrow_fee(&env, id)
    }

    /// Current pause bitmask (`0` when nothing is paused).
    pub fn get_pause_flags(env: Env) -> u32 {
        pause_flags(&env)
    }

    /// Ledger timestamp at which the current pause began, if paused.
    pub fn get_paused_at(env: Env) -> Option<u64> {
        env.storage().instance().get(&DataKey::PausedAt)
    }

    /// Emergency exit after a prolonged pause: once the accumulated paused time
    /// (across all pause cycles) plus the current pause span reaches
    /// `EMERGENCY_EXIT_DELAY_SECS`, the client or the freelancer can unwind a
    /// `Created` / `Funded` / `Disputed` escrow at its last agreed state.
    /// Unreleased funds return to the client (pro-rata to funders), except funds
    /// backing milestones the freelancer already submitted, which go to the
    /// freelancer; a `Disputed` escrow is split 50/50 with the rounding remainder
    /// to the client, and any dispute bond returns to its opener. The escrow ends
    /// `Cancelled`. Deliberately works while paused (and while frozen): it is the
    /// guaranteed way out. The admin can toggle the pause, but short unpauses do
    /// not reset the clock — only a full cooldown period of being fully unpaused
    /// does. Emits `("emerg", id) -> (to_client, to_freelancer)`.
    /// last agreed state, or collect committed funds still held in a `Cancelled`
    /// escrow (`funded_amount > released_amount`). Unreleased funds return to
    /// the client (pro-rata to funders), except funds backing milestones the
    /// freelancer already submitted, which go to the freelancer; a `Disputed`
    /// escrow is split 50/50 with the rounding remainder to the client, and any
    /// dispute bond returns to its opener. Non-cancelled escrows end `Cancelled`
    /// and record their close time; already-`Cancelled` escrows keep their
    /// original close state without decrementing `OpenCount` again. Deliberately
    /// works while paused (and while frozen): it is the guaranteed way out. Note
    /// the admin can delay it by toggling the pause, which restarts the clock.
    pub fn emergency_withdraw(env: Env, id: u64, caller: Address) -> Result<(), EscrowError> {
        caller.require_auth();
        let mut c = load(&env, id)?;
        if caller != c.client && caller != c.freelancer {
            return Err(EscrowError::Unauthorized);
        }
        let now = env.ledger().timestamp();
        // Get the accumulated paused seconds across all pause cycles.
        let accumulated: u64 = env
            .storage()
            .instance()
            .get::<_, u64>(&DataKey::AccumulatedPausedSecs)
            .unwrap_or(0);
        // Get the current pause span: if currently paused, how long since PausedAt;
        // otherwise 0.
        let current_pause_span: u64 = if Self::is_paused(env.clone()) {
            let paused_at: Option<u64> = env.storage().instance().get(&DataKey::PausedAt);
            paused_at
                .map(|at| now.checked_sub(at).unwrap_or(0))
                .unwrap_or(0)
        } else {
            0
        };
        // emergency_withdraw is available when accumulated + current pause span
        // reaches the delay threshold.
        let available = accumulated
            .checked_add(current_pause_span)
            .map(|total| total >= EMERGENCY_EXIT_DELAY_SECS)
            .unwrap_or(false);
        if !available {
            return Err(EscrowError::EmergencyExitNotAvailable);
        }
        let already_cancelled = c.status == ContractStatus::Cancelled;
        if !matches!(
            c.status,
            ContractStatus::Created
                | ContractStatus::Funded
                | ContractStatus::Disputed
                | ContractStatus::Cancelled
        ) {
            return Err(EscrowError::InvalidStatus);
        }
        let was_disputed = c.status == ContractStatus::Disputed;
        let held = c
            .funded_amount
            .checked_sub(c.released_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if already_cancelled && held <= 0 {
            return Err(EscrowError::InvalidStatus);
        }
        let to_freelancer = if was_disputed {
            held / 2
        } else {
            let committed = locked_backing(&env, &c)?.min(held);
            if committed > 0 {
                // Submitted milestones are treated as delivered, and milestones
                // locked by a scoped dispute are settled on the freelancer side
                // of the emergency split: both are marked released.
                for i in 0..c.milestones.len() {
                    let mut m = c.milestones.get(i).unwrap();
                    if !m.released
                        && (submitted_at(&env, id, i).is_some()
                            || milestone_dispute(&env, id, i).is_some())
                    {
                        m.released = true;
                        c.milestones.set(i, m);
                        clear_submitted(&env, id, i);
                        clear_milestone_paid(&env, id, i);
                        clear_milestone_dispute(&env, id, i);
                    }
                }
            }
            committed
        };
        let to_client = held - to_freelancer;
        pay_out(&env, &c, to_freelancer)?;
        refund_funders(&env, &c, to_client)?;
        c.released_amount = c
            .released_amount
            .checked_add(to_freelancer)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        c.refunded_amount = c
            .refunded_amount
            .checked_add(to_client)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        c.funded_amount = c.released_amount;
        if !already_cancelled {
            // Dedicated emergency edge (outside the normal lifecycle machine):
            // Created / Funded / Disputed -> Cancelled.
            c.status = ContractStatus::Cancelled;
            record_closed_at(&env, &c);
        }
        sub_liability(&env, &c.token, held)?;
        // Return any dispute bond to whoever posted it.
        let bond_key = DataKey::DisputeBond(id);
        if let Some((opener, bond)) = env
            .storage()
            .persistent()
            .get::<_, (Address, i128)>(&bond_key)
        {
            env.storage().persistent().remove(&bond_key);
            transfer_payout(&env, &c.token, &opener, bond)?;
            sub_liability(&env, &c.token, bond)?;
        }
        // Emergency exit bypasses normal dispute settlement, so clear the
        // dispute-only persistent state explicitly.
        if was_disputed {
            env.storage().persistent().remove(&DataKey::DisputeOpenedAt(id));
            env.storage().persistent().remove(&DataKey::Evidence(id));
        }
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &c.token);
        save(&env, &c);
        env.events()
            .publish((symbol_short!("emerg"), id), (to_client, to_freelancer));
        Ok(())
    }

    /// Returns the ETA (in seconds from now) until `emergency_withdraw` becomes
    /// available. Some: `Some(eta_secs)` means `eta_secs` more seconds must elapse
    /// before the exit clock is satisfied. None: the exit is already available
    /// (accumulated paused time + current pause span >= EMERGENCY_EXIT_DELAY_SECS).
    pub fn get_emergency_exit_eta(env: Env) -> Option<u64> {
        let now = env.ledger().timestamp();
        let accumulated: u64 = env
            .storage()
            .instance()
            .get::<_, u64>(&DataKey::AccumulatedPausedSecs)
            .unwrap_or(0);
        let current_pause_span: u64 = if Self::is_paused(env.clone()) {
            let paused_at: Option<u64> = env.storage().instance().get(&DataKey::PausedAt);
            paused_at
                .map(|at| now.checked_sub(at).unwrap_or(0))
                .unwrap_or(0)
        } else {
            0
        };
        let total = accumulated
            .checked_add(current_pause_span)?
            .checked_sub(EMERGENCY_EXIT_DELAY_SECS)?;
        Some(total)
    }

    /// `true` iff any pause category is set (see `get_pause_flags`).
    pub fn is_paused(env: Env) -> bool {
        pause_flags(&env) != 0
    }

    /// Returns the active per-token liability counter.
    pub fn get_liability(env: Env, token: Address) -> i128 {
        liability_of(&env, &token)
    }

    /// Outstanding claimable credit for `(recipient, token)`; `0` if none.
    pub fn get_claimable(env: Env, recipient: Address, token: Address) -> i128 {
        claimable_of(&env, &recipient, &token)
    }

    /// Claims a previously-recorded claimable credit for `recipient`.
    ///
    /// When a payout transfer fails (see `transfer_checked`), the amount is
    /// credited under `DataKey::Claimable(recipient, token)` and kept in the
    /// token liability. This retries the transfer, so the recipient can collect
    /// once it can receive again: on success the credit is cleared and the
    /// liability reduced, and the amount paid is returned. Returns `0` when
    /// there is nothing to claim or the retry still fails (the credit is
    /// preserved for a later claim). Gated by `PAUSE_RELEASE`.
    pub fn claim_funds(env: Env, recipient: Address, token: Address) -> Result<i128, EscrowError> {
        require_not_paused(&env, PAUSE_RELEASE)?;
        recipient.require_auth();
        let amount = claimable_of(&env, &recipient, &token);
        if amount <= 0 {
            return Ok(0);
        }
        let this = env.current_contract_address();
        let client = token::Client::new(&env, &token);
        if !matches!(client.try_transfer(&this, &recipient, &amount), Ok(Ok(()))) {
            // Still unable to receive: keep the credit for a later retry.
            return Ok(0);
        }
        env.storage()
            .persistent()
            .remove(&DataKey::Claimable(recipient.clone(), token.clone()));
        sub_liability(&env, &token, amount)?;
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &token);
        Ok(amount)
    }

    /// Admin-only: sweeps untracked token surplus above aggregate liabilities.
    pub fn sweep_surplus(env: Env, token: Address, to: Address) -> Result<i128, EscrowError> {
        require_admin(&env)?;
        let this = env.current_contract_address();
        if to == this {
            return Err(EscrowError::InvalidParties);
        }
        let token_client = token::Client::new(&env, &token);
        let balance = token_client.balance(&this);
        let liability = liability_of(&env, &token);
        let surplus = balance.checked_sub(liability).unwrap_or(0);
        if surplus <= 0 {
            return Err(EscrowError::NoSurplus);
        }
        transfer_checked(&env, &token, &this, &to, surplus)?;
        events::sweep(&env, &token, &to, surplus);
        Ok(surplus)
    }

    /// Freelancer sets a separate payout address for this escrow. Subsequent
    /// `release_milestone`, `resolve_dispute` and `pay_bonus` payouts go to
    /// `payout` instead of the freelancer's own address. Reputation still
    /// accrues to the freelancer.
    ///
    /// Only callable while the escrow is `Created` or `Funded`; rejected with
    /// `InvalidStatus` while a dispute is open. `payout` must not be the
    /// contract address or the client (`InvalidParties`).
    ///
    /// **Incompatible with team splits.** When a team split has been configured
    /// via `set_team_split`, the team-split addresses already define where
    /// payouts go; a separate payout address would be silently ignored by
    /// `pay_out_with_fee`. This call therefore returns `InvalidSplitConfig`
    /// whenever a non-empty team split is active on the escrow, keeping the
    /// on-chain state consistent with what `get_payout_address` reports.
    pub fn set_payout_address(env: Env, id: u64, payout: Address) -> Result<(), EscrowError> {
        // Redirecting payouts is a release-side action, so it follows the
        // release pause category.
        require_not_paused(&env, PAUSE_RELEASE)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        c.freelancer.require_auth();
        if !matches!(c.status, ContractStatus::Created | ContractStatus::Funded) {
            return Err(EscrowError::InvalidStatus);
        }
        if payout == env.current_contract_address() || payout == c.client {
            return Err(EscrowError::InvalidParties);
        }
        // A team split already dictates where payouts go; a payout address
        // would never be used and would only mislead callers of get_payout_address.
        if !team_split(&env, id).is_empty() {
            return Err(EscrowError::InvalidSplitConfig);
        }
        let old = payee(&env, &c);
        let key = DataKey::Payout(id);
        env.storage().persistent().set(&key, &payout);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        events::payout(&env, id, old, payout);
        Ok(())
    }

    /// Returns the effective payout address for `id`.
    ///
    /// When a team split is configured (`set_team_split`), payouts are
    /// distributed across the split members; this function returns the
    /// freelancer's own address in that case because there is no single
    /// payout address. Use `get_team_split` to inspect the split members.
    /// When no team split is set, returns the dedicated payout address set by
    /// `set_payout_address`, or the freelancer's address if none was set.
    pub fn get_payout_address(env: Env, id: u64) -> Result<Address, EscrowError> {
        let c = load(&env, id)?;
        Ok(payee(&env, &c))
    }

    /// Freezes a single escrow agreement (admin only). While frozen, every
    /// party-initiated mutation on that escrow returns `EscrowFrozen`;
    /// `resolve_dispute` remains available so the admin can settle it.
    pub fn freeze_escrow(env: Env, id: u64, reason: Symbol) -> Result<(), EscrowError> {
        require_admin(&env)?;
        if !escrow_exists(&env, id) {
            if is_compacted(&env, id) {
                return Err(EscrowError::EscrowCompacted);
            }
            return Err(EscrowError::ContractNotFound);
        }
        if escrow_frozen(&env, id) {
            return Err(EscrowError::EscrowFrozen);
        }
        let key = DataKey::Frozen(id);
        env.storage().persistent().set(&key, &true);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        events::frozen(&env, id, reason);
        Ok(())
    }

    /// Unfreezes a frozen escrow agreement (admin only).
    pub fn unfreeze_escrow(env: Env, id: u64) -> Result<(), EscrowError> {
        require_admin(&env)?;
        if !escrow_exists(&env, id) {
            if is_compacted(&env, id) {
                return Err(EscrowError::EscrowCompacted);
            }
            return Err(EscrowError::ContractNotFound);
        }
        if !escrow_frozen(&env, id) {
            return Err(EscrowError::InvalidStatus);
        }
        env.storage().persistent().remove(&DataKey::Frozen(id));
        events::unfrozen(&env, id);
        Ok(())
    }

    /// Checks if a specific escrow is frozen.
    pub fn is_frozen(env: Env, id: u64) -> bool {
        escrow_frozen(&env, id)
    }

    /// Admin-only: maximum number of concurrently open (non-terminal) escrows a
    /// single client may hold. `0` (the default) keeps creation unlimited. A
    /// client at the cap gets `InvalidStatus` from every creation entry point
    /// and from a change order that would reopen a completed escrow. Emits
    /// `("max_open",) -> max`.
    pub fn set_max_open_escrows(env: Env, max: u32) -> Result<(), EscrowError> {
        require_admin(&env)?;
        env.storage().instance().set(&DataKey::MaxOpenEscrows, &max);
        bump_instance(&env);
        events::max_open_escrows(&env, max);
        Ok(())
    }

    /// Number of currently open (non-terminal) escrows created by `client`.
    /// Counts `Created`, `Funded` and `Disputed` escrows; every terminal
    /// transition (`Completed`, `Resolved`, `Cancelled`) decrements it.
    pub fn get_open_escrows(env: Env, client: Address) -> u32 {
        open_escrows(&env, &client)
    }

    /// Recomputes `client`'s open-escrow count from the client party index in
    /// bounded pages. Permissionless and resumable: repeat with the same `start`
    /// to retry a page, or advance by `ESCROW_INDEX_PAGE_SIZE` until the final
    /// page writes `OpenCount`. Emits `("recount",) -> open_count` when finalized.
    pub fn recount_open_escrows(env: Env, client: Address, start: u32, limit: u32) -> u32 {
        let progress_key = DataKey::OpenCountBackfill(client.clone());
        let progress: Option<(u32, u32)> = env.storage().persistent().get(&progress_key);

        let open_so_far = match (start, progress) {
            (0, Some((cursor, count))) if cursor > 0 => return count,
            (0, _) => 0,
            (_, Some((cursor, count))) => {
                if start != cursor {
                    return open_escrows(&env, &client);
                }
                count
            }
            (_, None) => return open_escrows(&env, &client),
        };

        let total = party_index_count(&env, &client, true);
        let page = core::cmp::min(limit, ESCROW_INDEX_PAGE_SIZE);
        let ids = read_party_index(&env, &client, start, page, true);
        let mut open = open_so_far;
        for id in ids.iter() {
            if is_compacted(&env, id) {
                continue;
            }
            if let Ok(c) = load(&env, id) {
                if matches!(
                    c.status,
                    ContractStatus::Created | ContractStatus::Funded | ContractStatus::Disputed
                ) {
                    open = open.saturating_add(1);
                }
            }
        }

        let next = start.saturating_add(ids.len());
        if page == 0 || ids.is_empty() || next >= total {
            write_open_escrows(&env, &client, open);
            env.storage().persistent().remove(&progress_key);
            env.events().publish((symbol_short!("recount"),), open);
        } else {
            env.storage()
                .persistent()
                .set(&progress_key, &(next, open));
            env.storage().persistent().extend_ttl(
                &progress_key,
                PERSISTENT_TTL_THRESHOLD,
                PERSISTENT_TTL_EXTEND,
            );
        }
        open
    }

    /// Admin adds or removes `token` from the settlement-token allowlist.
    /// Stored in persistent `DataKey::AllowedToken(token)` with TTL extension.
    /// Removing a token does not affect existing escrows.
    /// Emits `("tok_allow",) -> (token, allowed)`.
    pub fn set_token_allowed(env: Env, token: Address, allowed: bool) -> Result<(), EscrowError> {
        require_admin(&env)?;
        if allowed && token == env.current_contract_address() {
            return Err(EscrowError::InvalidParties);
        }
        let key = DataKey::AllowedToken(token.clone());
        env.storage().persistent().set(&key, &allowed);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        events::token_allowed(&env, &token, allowed);
        Ok(())
    }

    /// Whether `token` is currently on the settlement-token allowlist.
    pub fn is_token_allowed(env: Env, token: Address) -> bool {
        env.storage()
            .persistent()
            .get::<_, bool>(&DataKey::AllowedToken(token))
            .unwrap_or(false)
    }

    /// Admin enables or disables token-allowlist enforcement for escrow
    /// creation (disabled by default). When enabled, all creation paths reject
    /// unlisted tokens with `InvalidParties`.
    /// Emits `("allowlist",) -> enabled`.
    pub fn set_allowlist_enabled(env: Env, enabled: bool) -> Result<(), EscrowError> {
        require_admin(&env)?;
        env.storage()
            .instance()
            .set(&DataKey::AllowlistEnabled, &enabled);
        bump_instance(&env);
        events::allowlist_enabled(&env, enabled);
        Ok(())
    }

    /// Whether token-allowlist enforcement is currently enabled (`false` by default).
    pub fn is_allowlist_enabled(env: Env) -> bool {
        env.storage()
            .instance()
            .get::<_, bool>(&DataKey::AllowlistEnabled)
            .unwrap_or(false)
    }

    /// Creates a new escrow agreement. Returns the escrow id.
    pub fn create_contract(
        env: Env,
        client: Address,
        freelancer: Address,
        token: Address,
        milestone_amounts: Vec<i128>,
    ) -> Result<u64, EscrowError> {
        build_escrow(env, client, freelancer, token, milestone_amounts, false, DEFAULT_REVIEW_WINDOW_SECS)
    }

    /// Same as `create_contract` with a custom review window for submitted
    /// milestones (`MIN_REVIEW_WINDOW_SECS..=MAX_REVIEW_WINDOW_SECS`, i.e. 1 hour
    /// to 30 days, else `InvalidReviewWindow`).
    pub fn create_contract_with_review(
        env: Env,
        client: Address,
        freelancer: Address,
        token: Address,
        milestone_amounts: Vec<i128>,
        review_window_secs: u64,
    ) -> Result<u64, EscrowError> {
        if !(MIN_REVIEW_WINDOW_SECS..=MAX_REVIEW_WINDOW_SECS).contains(&review_window_secs) {
            return Err(EscrowError::InvalidReviewWindow);
        }
        build_escrow(
            env,
            client,
            freelancer,
            token,
            milestone_amounts,
            false,
            review_window_secs,
        )
    }

    /// Validates, creates and fully funds an escrow in one call (client and
    /// freelancer signatures, one escrow write). Same validation as
    /// `create_contract`; emits `created`, `accepted`, then `deposit`.
    pub fn create_and_fund(
        env: Env,
        client: Address,
        freelancer: Address,
        token: Address,
        milestone_amounts: Vec<i128>,
    ) -> Result<u64, EscrowError> {
        build_escrow(env, client, freelancer, token, milestone_amounts, true, DEFAULT_REVIEW_WINDOW_SECS)
    }

    /// Freelancer accepts an escrow while it is still `Created`.
    /// Repeated acceptance is an idempotent no-op. Emits `(1, "accepted", id)`
    /// only when acceptance is first recorded.
    pub fn accept_escrow(env: Env, id: u64) -> Result<(), EscrowError> {
        let c = load(&env, id)?;
        c.freelancer.require_auth();
        if c.status != ContractStatus::Created {
            return Err(EscrowError::InvalidStatus);
        }
        let accepted_key = DataKey::Accepted(id);
        if env
            .storage()
            .persistent()
            .get::<_, bool>(&accepted_key)
            .unwrap_or(false)
        {
            return Ok(());
        }
        env.storage().persistent().set(&accepted_key, &true);
        env.storage().persistent().extend_ttl(
            &accepted_key,
            PERSISTENT_TTL_THRESHOLD,
            PERSISTENT_TTL_EXTEND,
        );
        events::accepted(&env, id);
        Ok(())
    }

    /// Whether the freelancer has accepted this escrow.
    pub fn is_accepted(env: Env, id: u64) -> bool {
        env.storage()
            .persistent()
            .get(&DataKey::Accepted(id))
            .unwrap_or(false)
    }

    /// Creates an escrow whose milestones must be released strictly in order
    /// (same validation as `create_contract`). Emits `("seq", id) -> true`.
    pub fn create_contract_sequential(
        env: Env,
        client: Address,
        freelancer: Address,
        token: Address,
        milestone_amounts: Vec<i128>,
    ) -> Result<u64, EscrowError> {
        let id = build_escrow(
            env.clone(),
            client,
            freelancer,
            token,
            milestone_amounts,
            false,
            DEFAULT_REVIEW_WINDOW_SECS,
        )?;
        let key = DataKey::Sequential(id);
        env.storage().persistent().set(&key, &true);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        events::sequential(&env, id, true);
        Ok(id)
    }

    /// Lowest unreleased milestone index, or `None` once every milestone is
    /// released (works for both sequential and non-sequential escrows).
    pub fn next_releasable(env: Env, id: u64) -> Result<Option<u32>, EscrowError> {
        let c = load(&env, id)?;
        Ok(first_unreleased(&env, &c))
    }

    /// Freelancer configures fixed basis-point shares for a team of up to five
    /// payees. Only while `Created` and before any deposit; shares must be
    /// non-zero, unique, exclude the client / contract and sum to 10,000 bps.
    ///
    /// **Incompatible with a dedicated payout address.** If the freelancer has
    /// already called `set_payout_address` on this escrow, this call returns
    /// `InvalidSplitConfig`. Remove the payout address (or create a fresh
    /// escrow) before configuring a team split, so the two routing mechanisms
    /// can never contradict each other.
    pub fn set_team_split(
        env: Env,
        id: u64,
        payees: Vec<(Address, u32)>,
    ) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CREATE)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        c.freelancer.require_auth();
        if c.status != ContractStatus::Created || c.funded_amount != 0 {
            return Err(EscrowError::InvalidStatus);
        }
        // A dedicated payout address conflicts with team-split routing; reject early.
        if env.storage().persistent().has(&DataKey::Payout(id)) {
            return Err(EscrowError::InvalidSplitConfig);
        }
        let len = payees.len();
        if len == 0 || len > 5 {
            return Err(EscrowError::InvalidSplitConfig);
        }
        let this = env.current_contract_address();
        let mut total: u32 = 0;
        for i in 0..len {
            let (payee, bps) = payees.get(i).unwrap();
            if bps == 0 || payee == c.client || payee == this {
                return Err(EscrowError::InvalidSplitConfig);
            }
            for j in (i + 1)..len {
                if payee == payees.get(j).unwrap().0 {
                    return Err(EscrowError::InvalidSplitConfig);
                }
            }
            total = total
                .checked_add(bps)
                .ok_or(EscrowError::InvalidSplitConfig)?;
        }
        if total as i128 != BPS_DENOMINATOR {
            return Err(EscrowError::InvalidSplitConfig);
        }
        let key = DataKey::Team(id);
        env.storage().persistent().set(&key, &payees);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        events::team(&env, id, len);
        Ok(())
    }

    /// Returns the configured team split, or an empty vector if none is set.
    pub fn get_team_split(env: Env, id: u64) -> Vec<(Address, u32)> {
        team_split(&env, id)
    }

    /// Client deposits `amount` of the escrow token into the contract.
    pub fn deposit_funds(env: Env, id: u64, amount: i128) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_DEPOSIT)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        let client = c.client.clone();
        apply_deposit(&env, &mut c, &client, amount)
    }

    /// Any address (sponsor, grants program, employer...) deposits `amount` of
    /// the escrow token from `funder`. Contributions are tracked per funder and
    /// refunds are routed back pro-rata to the actual funders.
    pub fn deposit_from(env: Env, id: u64, funder: Address, amount: i128) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_DEPOSIT)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        apply_deposit(&env, &mut c, &funder, amount)
    }

    /// Lets a funder withdraw part or all of their own deposit while the escrow
    /// is still `Created` (not frozen, not funded/cancelled/terminal). Reduces
    /// the funder's contribution, `funded_amount`, and token liability; removes
    /// the funder from the map at zero and clears any pending settlement
    /// proposal. Emits `("wd_dep", id) -> (funder, amount, funded_amount)`.
    pub fn withdraw_deposit(
        env: Env,
        id: u64,
        funder: Address,
        amount: i128,
    ) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_DEPOSIT)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        funder.require_auth();
        if c.status != ContractStatus::Created {
            return Err(EscrowError::InvalidStatus);
        }
        if amount <= 0 {
            return Err(EscrowError::InvalidAmount);
        }
        let key = DataKey::Funders(id);
        let mut funders: Map<Address, i128> = env
            .storage()
            .persistent()
            .get(&key)
            .unwrap_or_else(|| Map::new(&env));
        let contribution = funders.get(funder.clone()).unwrap_or(0);
        if amount > contribution {
            return Err(EscrowError::InvalidAmount);
        }
        let held = c
            .funded_amount
            .checked_sub(c.released_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if amount > held {
            return Err(EscrowError::InsufficientFunds);
        }
        let new_contribution = contribution
            .checked_sub(amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let new_funded = c
            .funded_amount
            .checked_sub(amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        transfer_checked(
            &env,
            &c.token,
            &env.current_contract_address(),
            &funder,
            amount,
        )?;
        if new_contribution == 0 {
            funders.remove(funder.clone());
        } else {
            funders.set(funder.clone(), new_contribution);
        }
        if funders.is_empty() {
            env.storage().persistent().remove(&key);
        } else {
            env.storage().persistent().set(&key, &funders);
            env.storage().persistent().extend_ttl(
                &key,
                PERSISTENT_TTL_THRESHOLD,
                PERSISTENT_TTL_EXTEND,
            );
        }
        c.funded_amount = new_funded;
        clear_settlement(&env, c.id);
        sub_liability(&env, &c.token, amount)?;
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &c.token);
        save(&env, &c);
        env.events()
            .publish((symbol_short!("wd_dep"), id), (funder, amount, new_funded));
        Ok(())
    }

    /// Returns the map of funder -> contribution for an escrow.
    pub fn get_funders(env: Env, id: u64) -> Map<Address, i128> {
        env.storage()
            .persistent()
            .get(&DataKey::Funders(id))
            .unwrap_or_else(|| Map::new(&env))
    }

    /// Freelancer marks a milestone as delivered, starting the review clock.
    /// The escrow must be `Funded`, the milestone `Pending`, and its unpaid
    /// amount covered by `funded - released - (already submitted backing)`.
    /// Emits `(1, "submit", id) -> SubmitEvent { index, submitted_at }`.
    pub fn submit_milestone(env: Env, id: u64, index: u32) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_RELEASE)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        // Stream escrows pay out only through `withdraw_vested` / `stop_stream`.
        if is_stream(&env, id) {
            return Err(EscrowError::InvalidStatus);
        }
        c.freelancer.require_auth();
        if c.status != ContractStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }
        let m = c
            .milestones
            .get(index)
            .ok_or(EscrowError::MilestoneNotFound)?;
        if m.released || is_reclaimed(&env, id, index) || submitted_at(&env, id, index).is_some() {
            return Err(EscrowError::MilestoneAlreadyReleased);
        }
        let remaining = m.amount - milestone_paid(&env, id, index);
        let available = c
            .funded_amount
            .checked_sub(c.released_amount)
            .and_then(|v| v.checked_sub(submitted_backing(&env, &c).ok()?))
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if available < remaining {
            return Err(EscrowError::InsufficientFunds);
        }
        let now = env.ledger().timestamp();
        let key = DataKey::Submitted(id, index);
        env.storage().persistent().set(&key, &now);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        events::submit(&env, id, index, now);
        Ok(())
    }

    /// Freelancer claims a submitted milestone once its review window has
    /// elapsed (`now >= submitted_at + review_window`). Not available while the
    /// escrow is `Disputed`; still available after the client cancelled, since
    /// submitted funds are kept in escrow. Emits `(1, "claim", id) -> ClaimEvent { index, amount }`.
    pub fn claim_milestone(env: Env, id: u64, index: u32) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_RELEASE)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        // Stream escrows pay out only through `withdraw_vested` / `stop_stream`.
        if is_stream(&env, id) {
            return Err(EscrowError::InvalidStatus);
        }
        c.freelancer.require_auth();
        if !matches!(c.status, ContractStatus::Funded | ContractStatus::Cancelled) {
            return Err(EscrowError::InvalidStatus);
        }
        let mut m = c
            .milestones
            .get(index)
            .ok_or(EscrowError::MilestoneNotFound)?;
        if m.released || is_reclaimed(&env, id, index) {
            return Err(EscrowError::MilestoneAlreadyReleased);
        }
        // A milestone-scoped dispute locks only this index.
        require_no_milestone_dispute(&env, id, index)?;
        // Sequential escrows pay strictly in order, also through the claim path.
        // After a cancel the order no longer applies: submitted work stays claimable.
        if c.status == ContractStatus::Funded
            && is_sequential(&env, id)
            && first_unreleased(&env, &c) != Some(index)
        {
            return Err(EscrowError::OutOfOrder);
        }
        let at = submitted_at(&env, id, index).ok_or(EscrowError::MilestoneNotSubmitted)?;
        let release_after = at
            .checked_add(review_window(&env, id))
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if env.ledger().timestamp() < release_after {
            return Err(EscrowError::ReviewWindowActive);
        }
        let paid = milestone_paid(&env, id, index);
        let remaining = m.amount - paid;
        if c.funded_amount - c.released_amount < remaining {
            return Err(EscrowError::InsufficientFunds);
        }
        let fee = pay_out(&env, &c, remaining)?;
        m.released = true;
        c.released_amount = c
            .released_amount
            .checked_add(remaining)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        c.milestones.set(index, m);
        if paid > 0 {
            clear_milestone_paid(&env, id, index);
        }
        clear_submitted(&env, id, index);
        let completed =
            c.status == ContractStatus::Funded && c.milestones.iter().all(|x| x.released);
        if completed {
            transition(&mut c, ContractStatus::Completed)?;
            record_closed_at(&env, &c);
        }
        clear_settlement(&env, id);
        sub_liability(&env, &c.token, remaining)?;
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &c.token);
        save(&env, &c);
        events::claim(&env, id, index, remaining);
        events::release(&env, &c, index, remaining, &payee(&env, &c), c.released_amount, fee);
        if completed {
            events::completed(&env, &c);
        }
        Ok(())
    }

    /// Lifecycle state of a milestone: `Pending`, `Submitted` or `Released`.
    pub fn get_milestone_status(env: Env, id: u64, index: u32) -> Result<MilestoneStatus, EscrowError> {
        let c = load(&env, id)?;
        let m = c
            .milestones
            .get(index)
            .ok_or(EscrowError::MilestoneNotFound)?;
        Ok(if m.released {
            MilestoneStatus::Released
        } else if submitted_at(&env, id, index).is_some() {
            MilestoneStatus::Submitted
        } else {
            MilestoneStatus::Pending
        })
    }

    /// Submission timestamp of a milestone, if submitted and not yet released.
    pub fn get_submitted_at(env: Env, id: u64, index: u32) -> Option<u64> {
        submitted_at(&env, id, index)
    }

    /// Review window (seconds) applied to submitted milestones of an escrow.
    pub fn get_review_window(env: Env, id: u64) -> Result<u64, EscrowError> {
        load(&env, id)?;
        Ok(review_window(&env, id))
    }

    /// Client approves a milestone and the freelancer is paid (accepts both
    /// `Pending` and `Submitted` milestones).
    pub fn release_milestone(env: Env, id: u64, index: u32) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_RELEASE)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        // Stream escrows pay out only through `withdraw_vested` / `stop_stream`.
        if is_stream(&env, id) {
            return Err(EscrowError::InvalidStatus);
        }
        c.client.require_auth();
        if !matches!(c.status, ContractStatus::Created | ContractStatus::Funded) {
            return Err(EscrowError::InvalidStatus);
        }
        let mut m = c
            .milestones
            .get(index)
            .ok_or(EscrowError::MilestoneNotFound)?;
        if m.released || is_reclaimed(&env, id, index) {
            return Err(EscrowError::MilestoneAlreadyReleased);
        }
        // A milestone-scoped dispute locks only this index.
        require_no_milestone_dispute(&env, id, index)?;
        if is_sequential(&env, id) && first_unreleased(&env, &c) != Some(index) {
            return Err(EscrowError::OutOfOrder);
        }
        // Only the remaining amount of a partially paid milestone is paid now.
        let paid = milestone_paid(&env, id, index);
        let remaining = m.amount - paid;
        if c.funded_amount - c.released_amount < remaining {
            return Err(EscrowError::InsufficientFunds);
        }
        let fee = pay_out(&env, &c, remaining)?;
        m.released = true;
        c.released_amount = c
            .released_amount
            .checked_add(remaining)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        c.milestones.set(index, m.clone());
        if paid > 0 {
            clear_milestone_paid(&env, id, index);
        }
        clear_submitted(&env, id, index);
        let completed = c.milestones.iter().all(|x| x.released);
        if completed {
            transition(&mut c, ContractStatus::Completed)?;
            record_closed_at(&env, &c);
        }
        clear_settlement(&env, id);
        sub_liability(&env, &c.token, remaining)?;
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &c.token);
        save(&env, &c);
        events::release(&env, &c, index, remaining, &payee(&env, &c), c.released_amount, fee);
        if completed {
            events::completed(&env, &c);
        }
        Ok(())
    }

    /// Client releases any portion of a milestone (e.g. 50% on draft, 50% on
    /// final). The paid amount is tracked per milestone; once it reaches the
    /// milestone amount the milestone is released and completion is checked.
    /// Emits `(1, "rel_part", id) -> PartialReleaseEvent { index, amount, remaining }`.
    pub fn release_partial(env: Env, id: u64, index: u32, amount: i128) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_RELEASE)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        // Stream escrows pay out only through `withdraw_vested` / `stop_stream`.
        if is_stream(&env, id) {
            return Err(EscrowError::InvalidStatus);
        }
        c.client.require_auth();
        if !matches!(c.status, ContractStatus::Created | ContractStatus::Funded) {
            return Err(EscrowError::InvalidStatus);
        }
        let mut m = c
            .milestones
            .get(index)
            .ok_or(EscrowError::MilestoneNotFound)?;
        if m.released || is_reclaimed(&env, id, index) {
            return Err(EscrowError::MilestoneAlreadyReleased);
        }
        // A milestone-scoped dispute locks only this index.
        require_no_milestone_dispute(&env, id, index)?;
        if is_sequential(&env, id) && first_unreleased(&env, &c) != Some(index) {
            return Err(EscrowError::OutOfOrder);
        }
        let paid = milestone_paid(&env, id, index);
        let remaining = m.amount - paid;
        if amount <= 0 || amount > remaining {
            return Err(EscrowError::InvalidAmount);
        }
        if c.funded_amount - c.released_amount < amount {
            return Err(EscrowError::InsufficientFunds);
        }
        pay_out(&env, &c, amount)?;
        c.released_amount = c
            .released_amount
            .checked_add(amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let new_paid = paid + amount;
        let remaining_after = m.amount - new_paid;
        let mut completed = false;
        if remaining_after == 0 {
            m.released = true;
            c.milestones.set(index, m.clone());
            clear_milestone_paid(&env, id, index);
            clear_submitted(&env, id, index);
            if c.milestones.iter().all(|x| x.released) {
                transition(&mut c, ContractStatus::Completed)?;
                record_closed_at(&env, &c);
                completed = true;
            }
        } else {
            set_milestone_paid(&env, id, index, new_paid);
        }
        clear_settlement(&env, id);
        sub_liability(&env, &c.token, amount)?;
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &c.token);
        save(&env, &c);
        events::partial_release(&env, id, index, amount, remaining_after);
        if completed {
            events::completed(&env, &c);
        }
        Ok(())
    }

    /// How much of a milestone has been paid so far (its full amount once released).
    pub fn get_milestone_paid(env: Env, id: u64, index: u32) -> Result<i128, EscrowError> {
        let c = load(&env, id)?;
        let m = c
            .milestones
            .get(index)
            .ok_or(EscrowError::MilestoneNotFound)?;
        if m.released {
            return Ok(m.amount);
        }
        Ok(milestone_paid(&env, id, index))
    }

    /// Client approves several milestones in one call: all indices are
    /// validated first (all-or-nothing), the summed amount is paid out once and
    /// the escrow is saved once. Returns the total paid.
    pub fn release_milestones(env: Env, id: u64, indices: Vec<u32>) -> Result<i128, EscrowError> {
        require_not_paused(&env, PAUSE_RELEASE)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        // Stream escrows pay out only through `withdraw_vested` / `stop_stream`.
        if is_stream(&env, id) {
            return Err(EscrowError::InvalidStatus);
        }
        c.client.require_auth();
        if !matches!(c.status, ContractStatus::Created | ContractStatus::Funded) {
            return Err(EscrowError::InvalidStatus);
        }
        let count = indices.len();
        if count == 0 || count > MAX_MILESTONES {
            return Err(EscrowError::InvalidMilestones);
        }

        let mut total: i128 = 0;
        let mut paid_now: Vec<i128> = Vec::new(&env);
        for (pos, index) in indices.iter().enumerate() {
            for earlier in indices.iter().take(pos) {
                if earlier == index {
                    return Err(EscrowError::DuplicateIndex);
                }
            }
            let m = c
                .milestones
                .get(index)
                .ok_or(EscrowError::MilestoneNotFound)?;
            if m.released || is_reclaimed(&env, id, index) {
                return Err(EscrowError::MilestoneAlreadyReleased);
            }
            // Batch releases reject a milestone locked by a scoped dispute.
            require_no_milestone_dispute(&env, id, index)?;
            let remaining = m.amount - milestone_paid(&env, id, index);
            paid_now.push_back(remaining);
            total = total
                .checked_add(remaining)
                .ok_or(EscrowError::ArithmeticOverflow)?;
        }

        // Sequential escrows: every milestone before a requested index must be
        // already released, reclaimed, or part of this batch.
        if is_sequential(&env, id) {
            for index in indices.iter() {
                for j in 0..index {
                    let prior = c.milestones.get(j).ok_or(EscrowError::MilestoneNotFound)?;
                    if !prior.released && !is_reclaimed(&env, id, j) && !indices.contains(j) {
                        return Err(EscrowError::OutOfOrder);
                    }
                }
            }
        }

        let held = c
            .funded_amount
            .checked_sub(c.released_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if held < total {
            return Err(EscrowError::InsufficientFunds);
        }

        let mut fees: Vec<i128> = Vec::new(&env);
        let mut fee_total: i128 = 0;
        for amount in paid_now.iter() {
            let fee = fee_for(&env, &c, amount);
            fees.push_back(fee);
            fee_total = fee_total
                .checked_add(fee)
                .ok_or(EscrowError::ArithmeticOverflow)?;
        }
        pay_out_with_fee(&env, &c, total, fee_total)?;
        for (pos, index) in indices.iter().enumerate() {
            let mut m = c.milestones.get(index).unwrap();
            m.released = true;
            c.milestones.set(index, m.clone());
            if paid_now.get(pos as u32).unwrap() != m.amount {
                clear_milestone_paid(&env, id, index);
            }
            clear_submitted(&env, id, index);
        }
        c.released_amount = c
            .released_amount
            .checked_add(total)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let completed = c.milestones.iter().all(|x| x.released);
        if completed {
            transition(&mut c, ContractStatus::Completed)?;
            record_closed_at(&env, &c);
        }
        clear_settlement(&env, id);
        sub_liability(&env, &c.token, total)?;
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &c.token);
        save(&env, &c);
        let to = payee(&env, &c);
        let mut running = c
            .released_amount
            .checked_sub(total)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        for (pos, index) in indices.iter().enumerate() {
            let amount = paid_now.get(pos as u32).unwrap();
            running = running
                .checked_add(amount)
                .ok_or(EscrowError::ArithmeticOverflow)?;
            events::release(&env, &c, index, amount, &to, running, fees.get(pos as u32).unwrap());
        }
        events::batch_release(&env, id, count, total);
        if completed {
            events::completed(&env, &c);
        }
        Ok(total)
    }

    /// Client pays a bonus/tip directly to the freelancer.
    ///
    /// The transfer is made client -> freelancer and never touches the
    /// contract's held balance, so it cannot affect escrow accounting or a
    /// dispute split. Allowed on Funded or Completed escrows.
    pub fn pay_bonus(env: Env, id: u64, amount: i128) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_RELEASE)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        c.client.require_auth();
        if !matches!(c.status, ContractStatus::Funded | ContractStatus::Completed) {
            return Err(EscrowError::InvalidStatus);
        }
        if amount <= 0 {
            return Err(EscrowError::InvalidAmount);
        }

        // Direct client -> freelancer transfer; escrow balance is untouched.
        transfer_checked(&env, &c.token, &c.client, &payee(&env, &c), amount)?;

        // Cumulative per-escrow bonus.
        let bonus_key = DataKey::Bonus(id);
        let prev_bonus: i128 = env.storage().persistent().get(&bonus_key).unwrap_or(0);
        let cumulative = prev_bonus
            .checked_add(amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        env.storage().persistent().set(&bonus_key, &cumulative);
        env.storage().persistent().extend_ttl(
            &bonus_key,
            PERSISTENT_TTL_THRESHOLD,
            PERSISTENT_TTL_EXTEND,
        );

        // Cumulative per-freelancer bonus total.
        let total_key = DataKey::BonusTotal(c.freelancer.clone());
        let prev_total: i128 = env.storage().persistent().get(&total_key).unwrap_or(0);
        let new_total = prev_total
            .checked_add(amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        env.storage().persistent().set(&total_key, &new_total);
        env.storage().persistent().extend_ttl(
            &total_key,
            PERSISTENT_TTL_THRESHOLD,
            PERSISTENT_TTL_EXTEND,
        );

        events::bonus(&env, id, amount, cumulative);
        Ok(())
    }

    /// Returns the cumulative bonus paid on a given escrow.
    pub fn get_bonus(env: Env, id: u64) -> i128 {
        env.storage()
            .persistent()
            .get(&DataKey::Bonus(id))
            .unwrap_or(0)
    }

    /// Returns the cumulative bonus paid to a freelancer across all escrows.
    pub fn get_bonus_total(env: Env, freelancer: Address) -> i128 {
        env.storage()
            .persistent()
            .get(&DataKey::BonusTotal(freelancer))
            .unwrap_or(0)
    }

    /// Either party may raise a dispute, freezing releases until the admin resolves it.
    pub fn open_dispute(env: Env, id: u64, caller: Address) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_DISPUTE)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        caller.require_auth();
        if caller != c.client && caller != c.freelancer {
            return Err(EscrowError::Unauthorized);
        }
        if !matches!(c.status, ContractStatus::Created | ContractStatus::Funded) {
            return Err(EscrowError::InvalidStatus);
        }
        // Reject disputes on escrows that have no held funds: there is nothing
        // to resolve and a dispute would block expire_unfunded / cancel_contract.
        let held = c.funded_amount.saturating_sub(c.released_amount);
        if held <= 0 {
            return Err(EscrowError::InsufficientFunds);
        }
        // The opener posts a refundable bond before the status changes.
        let bond = dispute_bond(c.total_amount);
        transfer_checked(&env, &c.token, &caller, &env.current_contract_address(), bond)?;
        let bond_key = DataKey::DisputeBond(id);
        env.storage()
            .persistent()
            .set(&bond_key, &(caller.clone(), bond));
        env.storage()
            .persistent()
            .extend_ttl(&bond_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        // Record when the dispute clock started, so `resolve_expired_dispute`
        // can release the funds if no resolver ever acts.
        let opened_key = DataKey::DisputeOpenedAt(id);
        env.storage()
            .persistent()
            .set(&opened_key, &env.ledger().timestamp());
        env.storage().persistent().extend_ttl(
            &opened_key,
            PERSISTENT_TTL_THRESHOLD,
            PERSISTENT_TTL_EXTEND,
        );
        add_liability(&env, &c.token, bond)?;
        transition(&mut c, ContractStatus::Disputed)?;
        save(&env, &c);

        // Increment disputes_opened for the caller using checked arithmetic
        let outcome_key = DataKey::Outcomes(caller.clone());
        let mut caller_outcomes: Outcomes = env
            .storage()
            .persistent()
            .get(&outcome_key)
            .unwrap_or_default();
        caller_outcomes.disputes_opened = caller_outcomes
            .disputes_opened
            .checked_add(1)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        env.storage()
            .persistent()
            .set(&outcome_key, &caller_outcomes);
        env.storage().persistent().extend_ttl(
            &outcome_key,
            PERSISTENT_TTL_THRESHOLD,
            PERSISTENT_TTL_EXTEND,
        );

        events::dispute(&env, &c, &caller, bond);
        Ok(())
    }

    /// Client proposes a trusted arbiter for this escrow. The arbiter must be
    /// neither party, not the admin, and not the contract address. Only allowed
    /// while the escrow is `Created` with nothing deposited (same window as
    /// `set_terms`). Replaces any pending proposal. The arbiter does not take
    /// effect until the freelancer calls `accept_arbiter`.
    ///
    /// Emits `(1, "arb_prop", id) -> ArbiterProposedEvent { arbiter, proposed_by }`.
    pub fn propose_arbiter(env: Env, id: u64, arbiter: Address) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CREATE)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        c.client.require_auth();
        if c.status != ContractStatus::Created || c.funded_amount != 0 {
            return Err(EscrowError::InvalidStatus);
        }
        let admin_addr = admin(&env)?;
        let this = env.current_contract_address();
        // Reject the contract address, either party and the admin as arbiter.
        if arbiter == this
            || arbiter == c.client
            || arbiter == c.freelancer
            || arbiter == admin_addr
        {
            return Err(EscrowError::InvalidParties);
        }
        let key = DataKey::PendingArbiter(id);
        env.storage().persistent().set(&key, &arbiter);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        env.events().publish(
            (EVENT_SCHEMA_V, symbol_short!("arb_prop"), id),
            ArbiterProposedEvent {
                arbiter,
                proposed_by: c.client.clone(),
            },
        );
        Ok(())
    }

    /// Freelancer accepts the pending arbiter proposal. Once accepted, the
    /// arbiter address is stored under `DataKey::Arbiter(id)` and becomes
    /// the **only** account able to call `resolve_dispute` for this escrow;
    /// `vote_resolution` is rejected for it. Only allowed while the escrow is
    /// `Created` with nothing deposited.
    ///
    /// Emits `(1, "arb_set", id) -> ArbiterSetEvent { arbiter }`.
    pub fn accept_arbiter(env: Env, id: u64) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CREATE)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        c.freelancer.require_auth();
        if c.status != ContractStatus::Created || c.funded_amount != 0 {
            return Err(EscrowError::InvalidStatus);
        }
        let pending_key = DataKey::PendingArbiter(id);
        let arbiter: Address = env
            .storage()
            .persistent()
            .get(&pending_key)
            .ok_or(EscrowError::ChangeOrderNotFound)?;
        env.storage().persistent().remove(&pending_key);
        let arbiter_key = DataKey::Arbiter(id);
        env.storage().persistent().set(&arbiter_key, &arbiter);
        env.storage()
            .persistent()
            .extend_ttl(&arbiter_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        env.events().publish(
            (EVENT_SCHEMA_V, symbol_short!("arb_set"), id),
            ArbiterSetEvent {
                arbiter,
            },
        );
        Ok(())
    }

    /// Returns the confirmed per-escrow arbiter for `id`, or `None` if no
    /// arbiter has been appointed (i.e. the proposal was never accepted).
    pub fn get_arbiter(env: Env, id: u64) -> Option<Address> {
        env.storage().persistent().get(&DataKey::Arbiter(id))
    }

    /// Resolves a dispute (caller must be the admin or hold the `Resolver` role and
    /// must not be a party to the escrow), paying `freelancer_bps` (0..=10000) of the escrowed
    /// balance to the freelancer and refunding the rest to the client. The
    /// dispute bond is settled separately: it returns to the opener when
    /// `bond_to_opener` is true, otherwise it goes to the counterparty.
    ///
    /// **Per-escrow arbiter:** when both parties agreed on an arbiter via
    /// `propose_arbiter` / `accept_arbiter`, the named arbiter is the **only**
    /// account that may call `resolve_dispute` for that escrow. Admin and
    /// Resolver accounts receive `Unauthorized`; the `PanelRequired` check is
    /// skipped for the arbiter so high-value escrows can still be settled.
    ///
    /// Outcomes:
    /// If freelancer_bps >= DISPUTE_WIN_THRESHOLD_BPS (5_000 bps, or 50%),
    /// freelancer gets a dispute win and client gets a dispute loss.
    /// Otherwise, freelancer gets a loss and client gets a win.
    /// Note: this operation remains allowed even when the escrow is frozen.
    /// Escrows at or above `PANEL_THRESHOLD_AMOUNT` must be settled by the
    /// arbiter panel instead and return `PanelRequired` — unless a per-escrow
    /// arbiter has been appointed.
    pub fn resolve_dispute(
        env: Env,
        caller: Address,
        id: u64,
        freelancer_bps: u32,
        bond_to_opener: bool,
    ) -> Result<(), EscrowError> {
        caller.require_auth();
        let c = load(&env, id)?;
        if c.status != ContractStatus::Disputed {
            return Err(EscrowError::InvalidStatus);
        }
        if caller == c.client || caller == c.freelancer {
            return Err(EscrowError::Unauthorized);
        }
        if freelancer_bps as i128 > BPS_DENOMINATOR {
            return Err(EscrowError::InvalidSplit);
        }
        // Check whether this escrow has a per-escrow arbiter.
        let per_escrow_arbiter: Option<Address> = env
            .storage()
            .persistent()
            .get(&DataKey::Arbiter(id));
        if let Some(ref arbiter) = per_escrow_arbiter {
            // A named arbiter is active: only that address may resolve.
            // Admin and Resolver are locked out; PanelRequired is skipped.
            if caller != *arbiter {
                return Err(EscrowError::Unauthorized);
            }
        } else {
            // No per-escrow arbiter: apply the normal resolver/admin + panel check.
            if !holds_role(&env, Role::Resolver, &caller) {
                return Err(EscrowError::Unauthorized);
            }
            if c.total_amount >= PANEL_THRESHOLD_AMOUNT {
                return Err(EscrowError::PanelRequired);
            }
        }
        settle(&env, c, freelancer_bps, Some(bond_to_opener), true)
    }

    /// Either party locks a single milestone with a scoped dispute. Unlike
    /// `open_dispute` (which freezes the whole escrow), only the disputed
    /// milestone is locked: every other milestone keeps flowing through
    /// `release_milestone`, `release_partial`, `release_milestones`,
    /// `claim_milestone` and `reclaim_overdue`. The escrow itself stays
    /// `Funded`.
    ///
    /// The opener posts a refundable bond scaled to the milestone's unpaid
    /// amount (`dispute_bond(remaining)`); the bond joins the token liability
    /// until the dispute is resolved. Opening requires an unreleased,
    /// unreclaimed milestone whose unpaid amount is fully covered by held
    /// funds. Emits `(1, "mdisp", id) -> MilestoneDisputeEvent`.
    pub fn open_milestone_dispute(
        env: Env,
        id: u64,
        index: u32,
        caller: Address,
    ) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_DISPUTE)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        caller.require_auth();
        if caller != c.client && caller != c.freelancer {
            return Err(EscrowError::Unauthorized);
        }
        if c.status != ContractStatus::Funded {
            return Err(EscrowError::InvalidStatus);
        }
        let m = c
            .milestones
            .get(index)
            .ok_or(EscrowError::MilestoneNotFound)?;
        if m.released || is_reclaimed(&env, id, index) {
            return Err(EscrowError::MilestoneAlreadyReleased);
        }
        // The error enum is at the Soroban 50-case cap, so a second dispute on
        // the same milestone reuses the duplicate-entry code.
        if milestone_dispute(&env, id, index).is_some() {
            return Err(EscrowError::DuplicateIndex);
        }
        let remaining = m
            .amount
            .checked_sub(milestone_paid(&env, id, index))
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if remaining <= 0 {
            return Err(EscrowError::InvalidAmount);
        }
        let held = c
            .funded_amount
            .checked_sub(c.released_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if held < remaining {
            return Err(EscrowError::InsufficientFunds);
        }
        let bond = dispute_bond(remaining);
        transfer_checked(
            &env,
            &c.token,
            &caller,
            &env.current_contract_address(),
            bond,
        )?;
        set_milestone_dispute(&env, id, index, caller.clone(), remaining, bond);
        add_liability(&env, &c.token, bond)?;
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &c.token);
        // Deliberately no status transition: the escrow stays `Funded`.

        let outcome_key = DataKey::Outcomes(caller.clone());
        let mut caller_outcomes: Outcomes = env
            .storage()
            .persistent()
            .get(&outcome_key)
            .unwrap_or_default();
        caller_outcomes.disputes_opened = caller_outcomes
            .disputes_opened
            .checked_add(1)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        env.storage()
            .persistent()
            .set(&outcome_key, &caller_outcomes);
        env.storage().persistent().extend_ttl(
            &outcome_key,
            PERSISTENT_TTL_THRESHOLD,
            PERSISTENT_TTL_EXTEND,
        );

        events::milestone_dispute(&env, &c, index, &caller, remaining, bond);
        Ok(())
    }

    /// Settles one milestone-scoped dispute. The caller must hold the
    /// `Resolver` role (the admin holds it implicitly) and must not be a party
    /// to the escrow, exactly like `resolve_dispute`. `freelancer_bps`
    /// (0..=10000) of the disputed milestone's remaining amount is paid to the
    /// freelancer side via `pay_out`, and the rest is refunded to the funders
    /// with `refund_funders_shrink`. Only that milestone is marked settled; the
    /// bond is returned to the opener when `bond_to_opener` is true and to the
    /// counterparty otherwise. The escrow completes only when every milestone
    /// is settled. Emits `(1, "mres", id) -> MilestoneResolvedEvent`.
    pub fn resolve_milestone_dispute(
        env: Env,
        caller: Address,
        id: u64,
        index: u32,
        freelancer_bps: u32,
        bond_to_opener: bool,
    ) -> Result<(), EscrowError> {
        caller.require_auth();
        if !holds_role(&env, Role::Resolver, &caller) {
            return Err(EscrowError::Unauthorized);
        }
        let mut c = load(&env, id)?;
        if caller == c.client || caller == c.freelancer {
            return Err(EscrowError::Unauthorized);
        }
        // A cancelled escrow can still carry an unresolved milestone dispute:
        // its locked amount was kept in escrow by `cancel_contract`.
        if !matches!(c.status, ContractStatus::Funded | ContractStatus::Cancelled) {
            return Err(EscrowError::InvalidStatus);
        }
        if freelancer_bps as i128 > BPS_DENOMINATOR {
            return Err(EscrowError::InvalidSplit);
        }
        let (opener, remaining, bond) = milestone_dispute(&env, id, index)
            .ok_or(EscrowError::InvalidStatus)?;
        let mut m = c
            .milestones
            .get(index)
            .ok_or(EscrowError::MilestoneNotFound)?;
        if m.released {
            return Err(EscrowError::MilestoneAlreadyReleased);
        }
        let unpaid = m
            .amount
            .checked_sub(milestone_paid(&env, id, index))
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if unpaid != remaining {
            return Err(EscrowError::InvalidStatus);
        }
        let held = c
            .funded_amount
            .checked_sub(c.released_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if held < remaining {
            return Err(EscrowError::InsufficientFunds);
        }

        let to_freelancer = mul_bps(remaining, freelancer_bps);
        let to_client = remaining
            .checked_sub(to_freelancer)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        pay_out(&env, &c, to_freelancer)?;
        refund_funders_shrink(&env, &c, to_client)?;
        m.released = true;
        c.milestones.set(index, m);
        c.released_amount = c
            .released_amount
            .checked_add(to_freelancer)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        c.refunded_amount = c
            .refunded_amount
            .checked_add(to_client)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        c.funded_amount = c
            .funded_amount
            .checked_sub(to_client)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        clear_milestone_paid(&env, id, index);
        clear_submitted(&env, id, index);
        clear_milestone_dispute(&env, id, index);
        sub_liability(&env, &c.token, remaining)?;

        // Settle the bond outside the milestone split.
        let opener_is_freelancer = opener == c.freelancer;
        let bond_recipient = if bond_to_opener {
            opener.clone()
        } else if opener_is_freelancer {
            c.client.clone()
        } else {
            c.freelancer.clone()
        };
        transfer_checked(
            &env,
            &c.token,
            &env.current_contract_address(),
            &bond_recipient,
            bond,
        )?;
        sub_liability(&env, &c.token, bond)?;

        record_dispute_outcomes(&env, &c, freelancer_bps)?;

        // Completion check: the escrow closes only once every milestone is
        // settled (an open milestone dispute always blocks its own milestone).
        let mut completed = false;
        if c.status == ContractStatus::Funded && c.milestones.iter().all(|x| x.released) {
            transition(&mut c, ContractStatus::Completed)?;
            record_closed_at(&env, &c);
            completed = true;
        }
        clear_settlement(&env, id);
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &c.token);
        #[cfg(any(test, debug_assertions))]
        check_invariants(&c);
        save(&env, &c);
        events::milestone_resolved(
            &env,
            &c,
            index,
            freelancer_bps,
            to_freelancer,
            to_client,
            bond,
            &bond_recipient,
        );
        if completed {
            events::completed(&env, &c);
        }
        Ok(())
    }

    /// Open milestone-scoped dispute record `(opener, remaining, bond)` for a
    /// milestone, if any.
    pub fn get_milestone_dispute(env: Env, id: u64, index: u32) -> Option<(Address, i128, i128)> {
        milestone_dispute(&env, id, index)
    }

    /// Admin bootstraps the arbiter panel when none exists. Replacing an
    /// existing panel requires `schedule_panel_change` and its timelock.
    pub fn set_panel(env: Env, members: Vec<Address>, threshold: u32) -> Result<(), EscrowError> {
        require_admin(&env)?;
        if env.storage().instance().has(&DataKey::Panel) {
            return Err(EscrowError::UpgradeNotReady);
        }
        validate_panel(&members, threshold)?;
        let len = members.len();
        env.storage()
            .instance()
            .set(&DataKey::Panel, &Panel { members, threshold });
        bump_instance(&env);
        events::panel(&env, len, threshold);
        Ok(())
    }

    /// Admin schedules a panel change. The new panel only takes effect after
    /// `PARAM_DELAY_SECS` (48 h) have elapsed. Scheduling again resets the timer.
    ///
    /// Event: `("panel_sched",) -> (members, threshold, eta)`
    pub fn schedule_panel_change(
        env: Env,
        members: Vec<Address>,
        threshold: u32,
    ) -> Result<(), EscrowError> {
        require_admin(&env)?;
        validate_panel(&members, threshold)?;
        let eta = env
            .ledger()
            .timestamp()
            .checked_add(PARAM_DELAY_SECS)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let pending = PendingPanelChange {
            members,
            threshold,
            eta,
        };
        env.storage().instance().set(&DataKey::PendingPanel, &pending);
        bump_instance(&env);
        env.events().publish(
            (Symbol::new(&env, "panel_sched"),),
            (pending.members, pending.threshold, eta),
        );
        Ok(())
    }

    /// Admin cancels a scheduled panel change.
    ///
    /// Fails with `NoPendingUpgrade` if no change is pending.
    /// Event: `("panel_cncl",) -> (members, threshold)`
    pub fn cancel_panel_change(env: Env) -> Result<(), EscrowError> {
        require_admin(&env)?;
        let pending: PendingPanelChange = env
            .storage()
            .instance()
            .get(&DataKey::PendingPanel)
            .ok_or(EscrowError::NoPendingUpgrade)?;
        env.storage().instance().remove(&DataKey::PendingPanel);
        bump_instance(&env);
        env.events().publish(
            (Symbol::new(&env, "panel_cncl"),),
            (pending.members, pending.threshold),
        );
        Ok(())
    }

    /// Admin executes a scheduled panel change after `PARAM_DELAY_SECS`.
    ///
    /// Fails with `NoPendingUpgrade` if no change is pending, or
    /// `UpgradeNotReady` if the delay has not elapsed.
    /// Event: `("panel_exec",) -> (members, threshold)`
    pub fn execute_panel_change(env: Env) -> Result<(), EscrowError> {
        require_admin(&env)?;
        let pending: PendingPanelChange = env
            .storage()
            .instance()
            .get(&DataKey::PendingPanel)
            .ok_or(EscrowError::NoPendingUpgrade)?;
        if env.ledger().timestamp() < pending.eta {
            return Err(EscrowError::UpgradeNotReady);
        }
        env.storage().instance().remove(&DataKey::PendingPanel);
        env.storage().instance().set(
            &DataKey::Panel,
            &Panel {
                members: pending.members.clone(),
                threshold: pending.threshold,
            },
        );
        bump_instance(&env);
        env.events().publish(
            (Symbol::new(&env, "panel_exec"),),
            (pending.members, pending.threshold),
        );
        Ok(())
    }

    /// Returns the currently scheduled panel change, or `None` if none is pending.
    pub fn get_pending_panel_change(env: Env) -> Option<PendingPanelChange> {
        env.storage().instance().get(&DataKey::PendingPanel)
    }

    /// A current panel member votes on a disputed escrow's split: `freelancer_bps`
    /// (0..=10000) of the held balance to the freelancer. A member may change
    /// their vote at any time; the latest vote is the only one that counts.
    /// Parties to the escrow may not vote. Once `threshold` current members
    /// have voted for the same split, the escrow settles immediately, votes
    /// are cleared, and ("resolved", id) plus one ("vote", id) per counted
    ///
    /// **Per-escrow arbiter:** `vote_resolution` is rejected (`Unauthorized`)
    /// for any escrow that has an active per-escrow arbiter — those escrows must
    /// be settled by the named arbiter via `resolve_dispute`.
    /// vote are emitted. Deliberately works while the contract is paused and
    /// while the escrow is frozen, mirroring `resolve_dispute`: neither a pause
    /// nor a freeze may strand a high-value disputed escrow.
    pub fn vote_resolution(
        env: Env,
        member: Address,
        id: u64,
        freelancer_bps: u32,
    ) -> Result<(), EscrowError> {
        member.require_auth();
        bump_instance(&env);
        let c = load(&env, id)?;
        if c.status != ContractStatus::Disputed {
            return Err(EscrowError::InvalidStatus);
        }
        if member == c.client || member == c.freelancer {
            return Err(EscrowError::Unauthorized);
        }
        if freelancer_bps as i128 > BPS_DENOMINATOR {
            return Err(EscrowError::InvalidSplit);
        }
        // Per-escrow arbiter: panel voting is not available for this escrow.
        if env.storage().persistent().has(&DataKey::Arbiter(id)) {
            return Err(EscrowError::Unauthorized);
        }
        let panel: Panel = env
            .storage()
            .instance()
            .get(&DataKey::Panel)
            .ok_or(EscrowError::Unauthorized)?;
        if !panel.members.contains(&member) {
            return Err(EscrowError::Unauthorized);
        }
        let key = DataKey::Votes(id);
        let mut votes: Map<Address, u32> = env
            .storage()
            .persistent()
            .get(&key)
            .unwrap_or_else(|| Map::new(&env));
        votes.set(member.clone(), freelancer_bps);
        events::panel_vote(&env, id, member.clone(), freelancer_bps);
        env.storage().persistent().set(&key, &votes);
        env.storage().persistent().extend_ttl(
            &key,
            PERSISTENT_TTL_THRESHOLD,
            PERSISTENT_TTL_EXTEND,
        );
        // Only votes from members currently on the panel are tallied; stale
        // votes from removed members never reach the threshold.
        let mut counted: Vec<(Address, u32)> = Vec::new(&env);
        for v in votes.iter() {
            if panel.members.contains(&v.0) {
                counted.push_back((v.0, v.1));
            }
        }
        let mut winning_bps: u32 = 0;
        let mut winning_votes: u32 = 0;
        for (_, bps) in counted.iter() {
            let mut n: u32 = 0;
            for (_, other) in counted.iter() {
                if other == bps {
                    n += 1;
                }
            }
            if n > winning_votes {
                winning_votes = n;
                winning_bps = bps;
            }
        }
        if winning_votes >= panel.threshold {
            env.storage().persistent().remove(&key);
            settle(&env, c, winning_bps, None, true)?;
            for (voter, bps) in counted.iter() {
                events::panel_vote_tally(&env, id, voter, bps);
            }
        }
        Ok(())
    }

    /// Permissionless escape hatch for a `Disputed` escrow nobody resolves.
    /// Once the ledger timestamp reaches `opened_at + DISPUTE_TIMEOUT_SECS`
    /// (30 days from `open_dispute`), anyone may settle it: the held balance is
    /// split 50/50 (5,000 bps to the freelancer, rounding remainder to the
    /// client) through the shared `settle` helper and the dispute bond returns
    /// to its opener. Before the deadline it fails with `NotExpired`; on an
    /// escrow that is not `Disputed` it fails with `InvalidStatus`.
    ///
    /// Deliberately works while the escrow is frozen and while the contract is
    /// paused, mirroring `resolve_dispute`: neither a freeze nor a pause may
    /// keep funds stranded past the timeout. No resolver adjudicated this split,
    /// so the `Outcomes` win/loss counters are left untouched.
    /// Emits the normal `("resolved", id)` event plus the versioned timeout
    /// marker `(EVENT_SCHEMA_V, "dsp_tmo", id)` with a [`DisputeTimeoutEvent`].
    pub fn resolve_expired_dispute(env: Env, id: u64) -> Result<(), EscrowError> {
        bump_instance(&env);
        let c = load(&env, id)?;
        if c.status != ContractStatus::Disputed {
            return Err(EscrowError::InvalidStatus);
        }
        let opened_at: u64 = env
            .storage()
            .persistent()
            .get(&DataKey::DisputeOpenedAt(id))
            .ok_or(EscrowError::InvalidStatus)?;
        let deadline = opened_at
            .checked_add(DISPUTE_TIMEOUT_SECS)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if env.ledger().timestamp() < deadline {
            return Err(EscrowError::NotExpired);
        }
        settle(&env, c, DISPUTE_TIMEOUT_SPLIT_BPS, Some(true), false)?;
        events::dispute_timeout(&env, id, opened_at, DISPUTE_TIMEOUT_SPLIT_BPS);
        Ok(())
    }

    /// Client proposes extra milestones for an active (`Created` / `Funded`) or
    /// `Completed` escrow. `existing + new <= MAX_MILESTONES`, each amount
    /// >= `MIN_MILESTONE_AMOUNT`. Replaces any pending proposal.
    pub fn propose_change_order(env: Env, id: u64, amounts: Vec<i128>) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CREATE)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        // Stream escrows vest linearly and never carry milestone change orders.
        if is_stream(&env, id) {
            return Err(EscrowError::InvalidStatus);
        }
        c.client.require_auth();
        if !matches!(
            c.status,
            ContractStatus::Created | ContractStatus::Funded | ContractStatus::Completed
        ) {
            return Err(EscrowError::InvalidStatus);
        }
        let added = amounts.len();
        if added == 0 || c.milestones.len() + added > MAX_MILESTONES {
            return Err(EscrowError::InvalidMilestones);
        }
        let added_total = checked_milestone_total(&amounts)?;
        let new_total = c
            .total_amount
            .checked_add(added_total)
            .ok_or(EscrowError::InvalidAmount)?;
        if new_total > MAX_ESCROW_TOTAL {
            return Err(EscrowError::InvalidAmount);
        }
        let key = DataKey::ChangeOrder(id);
        env.storage().persistent().set(&key, &amounts);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        env.storage()
            .persistent()
            .remove(&DataKey::ChangeOrderDue(id));
        env.events()
            .publish((symbol_short!("chg_prop"), id), (added, added_total));
        Ok(())
    }

    /// Like `propose_change_order`, carrying due dates for appended milestones.
    /// Escrows with due dates need exactly one strictly increasing date per
    /// appended milestone, later than the last existing date; escrows without
    /// due dates need an empty `due_dates`. Else `InvalidMetadata`.
    pub fn propose_change_order_with_due(
        env: Env,
        id: u64,
        amounts: Vec<i128>,
        due_dates: Vec<u64>,
    ) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CREATE)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        if is_stream(&env, id) {
            return Err(EscrowError::InvalidStatus);
        }
        c.client.require_auth();
        if !matches!(
            c.status,
            ContractStatus::Created | ContractStatus::Funded | ContractStatus::Completed
        ) {
            return Err(EscrowError::InvalidStatus);
        }
        let added = amounts.len();
        if added == 0 || c.milestones.len() + added > MAX_MILESTONES {
            return Err(EscrowError::InvalidMilestones);
        }
        let existing: Vec<u64> = env
            .storage()
            .persistent()
            .get(&DataKey::MilestoneDue(id))
            .unwrap_or_else(|| Vec::new(&env));
        if existing.is_empty() {
            if !due_dates.is_empty() {
                return Err(EscrowError::InvalidMetadata);
            }
        } else {
            if due_dates.len() != added {
                return Err(EscrowError::InvalidMetadata);
            }
            let mut previous = existing.last().unwrap_or(0);
            for due in due_dates.iter() {
                if due <= previous {
                    return Err(EscrowError::InvalidMetadata);
                }
                previous = due;
            }
        }
        let added_total = checked_milestone_total(&amounts)?;
        let new_total = c
            .total_amount
            .checked_add(added_total)
            .ok_or(EscrowError::InvalidAmount)?;
        if new_total > MAX_ESCROW_TOTAL {
            return Err(EscrowError::InvalidAmount);
        }
        let key = DataKey::ChangeOrder(id);
        env.storage().persistent().set(&key, &amounts);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        let due_key = DataKey::ChangeOrderDue(id);
        if due_dates.is_empty() {
            env.storage().persistent().remove(&due_key);
        } else {
            env.storage().persistent().set(&due_key, &due_dates);
            env.storage().persistent().extend_ttl(
                &due_key,
                PERSISTENT_TTL_THRESHOLD,
                PERSISTENT_TTL_EXTEND,
            );
        }
        events::change_order_proposed(&env, id, added, added_total);
        Ok(())
    }

    /// Freelancer accepts the pending change order: the milestones are appended
    /// (existing ones are untouched), `total_amount` grows and the escrow is
    /// reopened as `Created` so the added amount must be funded, even if it was
    /// `Completed`. A reputation already issued for the escrow stays issued, so
    /// `issue_reputation` remains blocked for it. Returns `(added_count, added_total)`.
    pub fn accept_change_order(env: Env, id: u64) -> Result<(u32, i128), EscrowError> {
        require_not_paused(&env, PAUSE_CREATE)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        // Checked before the proposal lookup so a stream escrow always reports
        // InvalidStatus rather than ChangeOrderNotFound.
        if is_stream(&env, id) {
            return Err(EscrowError::InvalidStatus);
        }
        c.freelancer.require_auth();
        let key = DataKey::ChangeOrder(id);
        let amounts: Vec<i128> = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::ChangeOrderNotFound)?;
        if !matches!(
            c.status,
            ContractStatus::Created | ContractStatus::Funded | ContractStatus::Completed
        ) {
            return Err(EscrowError::InvalidStatus);
        }
        let added = amounts.len();
        if c.milestones.len() + added > MAX_MILESTONES {
            return Err(EscrowError::InvalidMilestones);
        }
        let added_total = checked_milestone_total(&amounts)?;
        let new_total = c
            .total_amount
            .checked_add(added_total)
            .ok_or(EscrowError::InvalidAmount)?;
        if new_total > MAX_ESCROW_TOTAL {
            return Err(EscrowError::InvalidAmount);
        }
        // Reopening a terminal (`Completed`) escrow consumes a fresh open slot,
        // subject to the same per-client cap as creation.
        let was_terminal = c.status == ContractStatus::Completed;
        if was_terminal {
            require_open_escrow_slot(&env, &c.client)?;
        }
        for amount in amounts.iter() {
            c.milestones.push_back(Milestone {
                amount,
                released: false,
            });
        }
        if let Some(due_dates) = env
            .storage()
            .persistent()
            .get::<_, Vec<u64>>(&DataKey::ChangeOrderDue(id))
        {
            let mut dates: Vec<u64> = env
                .storage()
                .persistent()
                .get(&DataKey::MilestoneDue(id))
                .unwrap_or_else(|| Vec::new(&env));
            for due in due_dates.iter() {
                dates.push_back(due);
            }
            let due_key = DataKey::MilestoneDue(id);
            env.storage().persistent().set(&due_key, &dates);
            env.storage().persistent().extend_ttl(
                &due_key,
                PERSISTENT_TTL_THRESHOLD,
                PERSISTENT_TTL_EXTEND,
            );
            env.storage()
                .persistent()
                .remove(&DataKey::ChangeOrderDue(id));
        }
        c.total_amount = new_total;
        // Dedicated, guarded reopen (not part of the normal lifecycle machine):
        // only Created / Funded / Completed may return to Created.
        c.status = ContractStatus::Created;
        env.storage().persistent().remove(&key);
        clear_settlement(&env, id);
        env.storage().persistent().remove(&DataKey::Amendment(id));
        // No longer terminal: drop the close timestamp and open a fresh funding window.
        env.storage().persistent().remove(&DataKey::ClosedAt(id));
        let fund_by = env
            .ledger()
            .timestamp()
            .checked_add(FUNDING_WINDOW_SECS)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let fund_key = DataKey::FundBy(id);
        env.storage().persistent().set(&fund_key, &fund_by);
        env.storage()
            .persistent()
            .extend_ttl(&fund_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        #[cfg(any(test, debug_assertions))]
        check_invariants(&c);
        save(&env, &c);
        if was_terminal {
            bump_open_escrows(&env, &c.client)?;
        }
        events::change_order_accepted(&env, id, added, added_total);
        Ok((added, added_total))
    }

    /// Freelancer rejects (removes) the pending change order. Rejection follows
    /// the same `PAUSE_CREATE` and freeze gates as proposing and accepting one.
    pub fn reject_change_order(env: Env, id: u64) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CREATE)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        c.freelancer.require_auth();
        bump_instance(&env);
        let key = DataKey::ChangeOrder(id);
        if !env.storage().persistent().has(&key) {
            return Err(EscrowError::ChangeOrderNotFound);
        }
        env.storage().persistent().remove(&key);
        env.storage()
            .persistent()
            .remove(&DataKey::ChangeOrderDue(id));
        events::change_order_rejected(&env, id);
        Ok(())
    }

    /// Pending change order amounts for an escrow, if any.
    pub fn get_change_order(env: Env, id: u64) -> Option<Vec<i128>> {
        env.storage().persistent().get(&DataKey::ChangeOrder(id))
    }

    /// Client commits optional per-milestone due dates (ledger timestamps).
    /// `dates` is either empty (clears any deadlines) or exactly one strictly
    /// increasing date per milestone, all strictly in the future, else
    /// `InvalidMetadata`. Only while `Created` with nothing deposited; frozen
    /// afterwards (`InvalidStatus`). Changing the schedule clears any prior
    /// freelancer acknowledgement. Emits `("m_due", id) -> dates`.
    pub fn set_milestone_due(env: Env, id: u64, dates: Vec<u64>) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CREATE)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        c.client.require_auth();
        if c.status != ContractStatus::Created || c.funded_amount != 0 {
            return Err(EscrowError::InvalidStatus);
        }
        let n = dates.len();
        if n != 0 && n != c.milestones.len() {
            return Err(EscrowError::InvalidMetadata);
        }
        let now = env.ledger().timestamp();
        let mut previous: Option<u64> = None;
        for due in dates.iter() {
            if due <= now {
                return Err(EscrowError::InvalidMetadata);
            }
            if let Some(prev) = previous {
                if due <= prev {
                    return Err(EscrowError::InvalidMetadata);
                }
            }
            previous = Some(due);
        }
        let key = DataKey::MilestoneDue(id);
        env.storage().persistent().set(&key, &dates);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        env.storage()
            .persistent()
            .remove(&DataKey::MilestoneDueAck(id));
        events::milestone_due(&env, id, dates);
        Ok(())
    }

    /// Freelancer acknowledges the escrow's current per-milestone due dates,
    /// making them enforceable via `reclaim_overdue`. Requires configured
    /// dates; gated by `PAUSE_CREATE` and freezes. Changing the dates clears
    /// the acknowledgement. Emits `("m_ack", id) -> ()`.
    pub fn accept_milestone_due(env: Env, id: u64) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CREATE)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        c.freelancer.require_auth();
        let dates: Vec<u64> = env
            .storage()
            .persistent()
            .get::<_, Vec<u64>>(&DataKey::MilestoneDue(id))
            .ok_or(EscrowError::InvalidMetadata)?;
        if dates.len() == 0 {
            return Err(EscrowError::InvalidMetadata);
        }
        let key = DataKey::MilestoneDueAck(id);
        env.storage().persistent().set(&key, &true);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        env.events().publish((symbol_short!("m_ack"), id), ());
        Ok(())
    }

    /// Due date (ledger timestamp) agreed for a milestone, if any.
    pub fn get_milestone_due(env: Env, id: u64, index: u32) -> Option<u64> {
        milestone_due(&env, id, index)
    }

    /// Whether the freelancer acknowledged the escrow's current due dates.
    pub fn is_milestone_due_acked(env: Env, id: u64) -> bool {
        milestone_due_acked(&env, id)
    }

    /// Client reclaims a milestone whose agreed due date has passed and that
    /// the freelancer never submitted. The reclaimed milestone absorbs the
    /// escrow's unfunded share first, so only its funded unpaid value is
    /// refunded to the funders; its unpaid amount is removed from
    /// `total_amount` and any refund from `funded_amount`. A partially paid
    /// milestone refunds only what is still unpaid. If the shrunk total equals
    /// `funded_amount` while `Created`, the escrow becomes `Funded`. Once no
    /// milestone is left outstanding the remainder is closed as `Cancelled`.
    /// Submitted milestones can never be reclaimed (`InvalidStatus`).
    /// Emits `("reclaim", id) -> (index, refund, status)`.
    pub fn reclaim_overdue(env: Env, id: u64, index: u32) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CANCEL)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        // Stream escrows pay out only through `withdraw_vested` / `stop_stream`.
        if is_stream(&env, id) {
            return Err(EscrowError::InvalidStatus);
        }
        c.client.require_auth();
        if !matches!(c.status, ContractStatus::Created | ContractStatus::Funded) {
            return Err(EscrowError::InvalidStatus);
        }
        let m = c
            .milestones
            .get(index)
            .ok_or(EscrowError::MilestoneNotFound)?;
        if m.released || is_reclaimed(&env, id, index) {
            return Err(EscrowError::MilestoneAlreadyReleased);
        }
        // A milestone-scoped dispute locks only this index.
        require_no_milestone_dispute(&env, id, index)?;
        // Submitted work is committed to the freelancer and cannot be clawed back.
        if submitted_at(&env, id, index).is_some() {
            return Err(EscrowError::InvalidStatus);
        }
        let due = milestone_due(&env, id, index).ok_or(EscrowError::InvalidMetadata)?;
        if !milestone_due_acked(&env, id) {
            return Err(EscrowError::InvalidStatus);
        }
        if env.ledger().timestamp() <= due {
            return Err(EscrowError::NotExpired);
        }

        let unpaid = m
            .amount
            .checked_sub(milestone_paid(&env, id, index))
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let held = c
            .funded_amount
            .checked_sub(c.released_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        // The reclaimed milestone absorbs the escrow's unfunded share first, so
        // only its funded unpaid value is refunded. Never refund more than held.
        let unfunded = c
            .total_amount
            .checked_sub(c.funded_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let funded_unpaid = unpaid.saturating_sub(unfunded).max(0);
        let refund = funded_unpaid.min(held).max(0);

        refund_funders_shrink(&env, &c, refund)?;
        c.refunded_amount = c
            .refunded_amount
            .checked_add(refund)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        c.funded_amount = c
            .funded_amount
            .checked_sub(refund)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        c.total_amount = c
            .total_amount
            .checked_sub(unpaid)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if c.status == ContractStatus::Created && c.funded_amount == c.total_amount {
            transition(&mut c, ContractStatus::Funded)?;
        }
        mark_reclaimed(&env, id, index);
        sub_liability(&env, &c.token, refund)?;

        // Nothing left outstanding: cancel the remainder (releasing any funds
        // still held for milestones that no longer exist).
        let outstanding = c
            .milestones
            .iter()
            .enumerate()
            .any(|(i, m)| !m.released && !is_reclaimed(&env, id, i as u32));
        if !outstanding {
            let leftover = c
                .funded_amount
                .checked_sub(c.released_amount)
                .ok_or(EscrowError::ArithmeticOverflow)?;
            if leftover > 0 {
                refund_funders_shrink(&env, &c, leftover)?;
                c.refunded_amount = c
                    .refunded_amount
                    .checked_add(leftover)
                    .ok_or(EscrowError::ArithmeticOverflow)?;
                c.funded_amount = c.released_amount;
                sub_liability(&env, &c.token, leftover)?;
            }
            transition(&mut c, ContractStatus::Cancelled)?;
            record_closed_at(&env, &c);
        }
        clear_settlement(&env, id);
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &c.token);
        #[cfg(any(test, debug_assertions))]
        check_invariants(&c);
        save(&env, &c);
            .publish((symbol_short!("reclaim"), id), (index, refund, c.status));
        events::milestone_reclaimed(&env, id, index, refund);
        Ok(())
    }

    /// Client commits a hash of the agreed job terms plus optional per-milestone
    /// deliverable spec hashes (0 or one per milestone, else `InvalidMetadata`).
    /// Only while `Created` with nothing deposited; frozen afterwards
    /// (`InvalidStatus`). Emits `(1, "terms", id) -> TermsEvent { terms_hash }`.
    pub fn set_terms(
        env: Env,
        id: u64,
        terms_hash: BytesN<32>,
        milestone_hashes: Vec<BytesN<32>>,
    ) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CREATE)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        c.client.require_auth();
        if c.status != ContractStatus::Created || c.funded_amount != 0 {
            return Err(EscrowError::InvalidStatus);
        }
        let n = milestone_hashes.len();
        if n != 0 && n != c.milestones.len() {
            return Err(EscrowError::InvalidMetadata);
        }
        let terms_key = DataKey::Terms(id);
        env.storage().persistent().set(&terms_key, &terms_hash);
        env.storage()
            .persistent()
            .extend_ttl(&terms_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        let specs_key = DataKey::MilestoneSpecs(id);
        env.storage().persistent().set(&specs_key, &milestone_hashes);
        env.storage()
            .persistent()
            .extend_ttl(&specs_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        events::terms(&env, id, terms_hash);
        Ok(())
    }

    /// Freelancer records a delivery hash for a milestone; it may be overwritten
    /// until the milestone is released. Emits `(1, "deliver", id) -> DeliverEvent { index, delivery_hash }`.
    pub fn deliver(
        env: Env,
        id: u64,
        index: u32,
        delivery_hash: BytesN<32>,
    ) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_RELEASE)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        c.freelancer.require_auth();
        if !matches!(
            c.status,
            ContractStatus::Created | ContractStatus::Funded | ContractStatus::Disputed
        ) {
            return Err(EscrowError::InvalidStatus);
        }
        let m = c
            .milestones
            .get(index)
            .ok_or(EscrowError::MilestoneNotFound)?;
        if m.released {
            return Err(EscrowError::MilestoneAlreadyReleased);
        }
        let key = DataKey::Delivery(id, index);
        env.storage().persistent().set(&key, &delivery_hash);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        events::deliver(&env, id, index, delivery_hash);
        Ok(())
    }

    /// Terms hash and per-milestone spec hashes, if committed.
    pub fn get_terms(env: Env, id: u64) -> Option<(BytesN<32>, Vec<BytesN<32>>)> {
        let terms: BytesN<32> = env.storage().persistent().get(&DataKey::Terms(id))?;
        let specs: Vec<BytesN<32>> = env
            .storage()
            .persistent()
            .get(&DataKey::MilestoneSpecs(id))
            .unwrap_or_else(|| Vec::new(&env));
        Some((terms, specs))
    }

    /// Delivery hash recorded for a milestone, if any.
    pub fn get_delivery(env: Env, id: u64, index: u32) -> Option<BytesN<32>> {
        env.storage().persistent().get(&DataKey::Delivery(id, index))
    }

    /// Anyone may expire an escrow that is still `Created` (not fully funded,
    /// nothing released) after its funding deadline. Any partial deposit is
    /// refunded to its funders (the client unless sponsors contributed) and the
    /// escrow is `Cancelled`. Emits `("expired", id) -> refund`.
    pub fn expire_unfunded(env: Env, id: u64) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CANCEL)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        if c.status != ContractStatus::Created || c.released_amount != 0 {
            return Err(EscrowError::InvalidStatus);
        }
        let fund_by: u64 = env
            .storage()
            .persistent()
            .get(&DataKey::FundBy(id))
            .ok_or(EscrowError::NotExpired)?;
        if env.ledger().timestamp() <= fund_by {
            return Err(EscrowError::NotExpired);
        }
        let refund = c.funded_amount;
        refund_funders(&env, &c, refund)?;
        c.refunded_amount = refund;
        c.funded_amount = 0;
        transition(&mut c, ContractStatus::Cancelled)?;
        record_closed_at(&env, &c);
        sub_liability(&env, &c.token, refund)?;
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &c.token);
        save(&env, &c);
        env.events().publish((symbol_short!("expired"), id), refund);
        Ok(())
    }

    /// Funding deadline (ledger timestamp) of an escrow; `0` if none is recorded.
    pub fn get_fund_by(env: Env, id: u64) -> u64 {
        env.storage()
            .persistent()
            .get(&DataKey::FundBy(id))
            .unwrap_or(0)
    }

    /// A party proposes a mutual settlement of the held balance: `freelancer_amount`
    /// to the freelancer and the rest to the client (`0 <= freelancer_amount <=
    /// funded - released`, else `InvalidAmount`). Allowed on `Created`, `Funded`
    /// and `Disputed` escrows; replaces any earlier (including expired) proposal
    /// and starts a fresh `SETTLEMENT_VALID_SECS` (7-day) validity window. Emits
    /// `("settle_p", id) -> (proposer, freelancer_amount)`.
    pub fn propose_settlement(
        env: Env,
        id: u64,
        proposer: Address,
        freelancer_amount: i128,
    ) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CANCEL)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        proposer.require_auth();
        if proposer != c.client && proposer != c.freelancer {
            return Err(EscrowError::Unauthorized);
        }
        if !matches!(
            c.status,
            ContractStatus::Created | ContractStatus::Funded | ContractStatus::Disputed
        ) {
            return Err(EscrowError::InvalidStatus);
        }
        let held = c
            .funded_amount
            .checked_sub(c.released_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if freelancer_amount < 0 || freelancer_amount > held {
            return Err(EscrowError::InvalidAmount);
        }
        let key = DataKey::Settlement(id);
        env.storage().persistent().set(
            &key,
            &SettlementProposal {
                proposer: proposer.clone(),
                freelancer_amount,
                created_at: env.ledger().timestamp(),
            },
        );
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        env.events()
            .publish((symbol_short!("settle_p"), id), (proposer, freelancer_amount));
        Ok(())
    }

    /// The *other* party accepts the pending settlement, echoing the proposed
    /// `freelancer_amount` (guards against a swapped proposal); a missing
    /// proposal, self-acceptance, a different amount, or an expired proposal
    /// (`now > created_at + SETTLEMENT_VALID_SECS`) fail with
    /// `SettlementMismatch`. Pays both sides, returns any dispute bond to its
    /// opener and closes the escrow as `Resolved` without the admin. Emits
    /// `("settled", id) -> (to_freelancer, to_client)`.
    pub fn accept_settlement(
        env: Env,
        id: u64,
        acceptor: Address,
        freelancer_amount: i128,
    ) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CANCEL)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        acceptor.require_auth();
        if acceptor != c.client && acceptor != c.freelancer {
            return Err(EscrowError::Unauthorized);
        }
        let key = DataKey::Settlement(id);
        let proposal: SettlementProposal = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::SettlementMismatch)?;
        if acceptor == proposal.proposer || freelancer_amount != proposal.freelancer_amount {
            return Err(EscrowError::SettlementMismatch);
        }
        let deadline = proposal
            .created_at
            .checked_add(SETTLEMENT_VALID_SECS)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if env.ledger().timestamp() > deadline {
            return Err(EscrowError::SettlementMismatch);
        }
        if !matches!(
            c.status,
            ContractStatus::Created | ContractStatus::Funded | ContractStatus::Disputed
        ) {
            return Err(EscrowError::InvalidStatus);
        }
        let held = c
            .funded_amount
            .checked_sub(c.released_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if freelancer_amount > held {
            return Err(EscrowError::InvalidAmount);
        }
        let to_freelancer = freelancer_amount;
        let to_client = held - to_freelancer;
        env.storage().persistent().remove(&key);
        pay_out(&env, &c, to_freelancer)?;
        refund_funders(&env, &c, to_client)?;
        c.released_amount = c
            .released_amount
            .checked_add(to_freelancer)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        c.refunded_amount = to_client;
        c.funded_amount = c.released_amount;
        // Dedicated mutual-settlement edge (outside the admin-driven lifecycle
        // machine): Created / Funded / Disputed -> Resolved, by both parties.
        c.status = ContractStatus::Resolved;
        record_closed_at(&env, &c);
        sub_liability(&env, &c.token, held)?;
        // The dispute is over: clear dispute state.
        env.storage()
            .persistent()
            .remove(&DataKey::DisputeOpenedAt(id));
        env.storage().persistent().remove(&DataKey::Evidence(id));
        env.storage().persistent().remove(&DataKey::Votes(id));
        let bond_key = DataKey::DisputeBond(id);
        if let Some((opener, bond)) = env
            .storage()
            .persistent()
            .get::<_, (Address, i128)>(&bond_key)
        {
            env.storage().persistent().remove(&bond_key);
            transfer_payout(&env, &c.token, &opener, bond)?;
            sub_liability(&env, &c.token, bond)?;
        }
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &c.token);
        save(&env, &c);
        env.events()
            .publish((symbol_short!("settled"), id), (to_freelancer, to_client));
        events::publish_escrow_settled_v2(
            &env,
            id,
            &EscrowSettledV2 {
                contract_id: id,
                to_freelancer,
                to_client,
                status: c.status,
            },
        );
        Ok(())
    }

    /// The proposer withdraws its pending settlement proposal (including an
    /// expired one).
    pub fn withdraw_settlement(env: Env, id: u64, proposer: Address) -> Result<(), EscrowError> {
        load(&env, id)?;
        proposer.require_auth();
        bump_instance(&env);
        let key = DataKey::Settlement(id);
        let proposal: SettlementProposal = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::SettlementMismatch)?;
        if proposal.proposer != proposer {
            return Err(EscrowError::Unauthorized);
        }
        env.storage().persistent().remove(&key);
        env.events().publish((symbol_short!("settle_w"), id), proposer);
        Ok(())
    }

    /// Pending settlement proposal, if any. Still returns the stored record
    /// after expiry; a proposal is expired (and `accept_settlement` rejects it)
    /// once `now > created_at + SETTLEMENT_VALID_SECS`.
    pub fn get_settlement(env: Env, id: u64) -> Option<SettlementProposal> {
        env.storage().persistent().get(&DataKey::Settlement(id))
    }

    /// from client cancellations (`was_resigned`), and increments the
    /// freelancer's resignation counter (`get_resignations`). Emits
    /// `("resign", id) -> refunded`.
    /// Freelancer resigns from a `Created` / `Funded` escrow. On a `Funded`
    /// stream escrow the vested-but-unwithdrawn pay is sent to the freelancer
    /// side first, the stream is stopped at the current timestamp, and only
    /// the unvested remainder is refunded to the client. On other escrows all
    /// unreleased funds go back to the client (pro-rata to funders). Already
    /// released milestones stay paid and the escrow is `Cancelled`. Recorded
    /// separately from client cancellations (`was_resigned`). Emits
    /// `("resign", id) -> refunded`.
    pub fn resign(env: Env, id: u64) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CANCEL)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        c.freelancer.require_auth();
        if !matches!(c.status, ContractStatus::Created | ContractStatus::Funded) {
            return Err(EscrowError::InvalidStatus);
        }
        let mut stream = if c.status == ContractStatus::Funded {
            load_stream(&env, id)
        } else {
            None
        };
        let held = c
            .funded_amount
            .checked_sub(c.released_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let to_freelancer = if let Some(stream) = stream.as_mut() {
            stream.stopped_at = Some(env.ledger().timestamp());
            stream_vested(&env, &c, stream)
                .checked_sub(stream.withdrawn)
                .ok_or(EscrowError::ArithmeticOverflow)?
                .max(0)
        } else {
            0
        };
        let refund = held
            .checked_sub(to_freelancer)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        pay_out(&env, &c, to_freelancer)?;
        refund_funders(&env, &c, refund)?;
        c.released_amount = c
            .released_amount
            .checked_add(to_freelancer)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if let Some(stream) = stream.as_mut() {
            stream.withdrawn = stream
                .withdrawn
                .checked_add(to_freelancer)
                .ok_or(EscrowError::ArithmeticOverflow)?;
        }
        c.refunded_amount = refund;
        c.funded_amount = c.released_amount;
        transition(&mut c, ContractStatus::Cancelled)?;
        record_closed_at(&env, &c);
        if stream.is_some() {
            clear_settlement(&env, id);
        }
        sub_liability(&env, &c.token, held)?;
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &c.token);
        save(&env, &c);
        if let Some(stream) = stream.as_ref() {
            save_stream(&env, id, stream);
        }
        // Clear submission and partial-payment markers for all unreleased
        // milestones.  The refund has already returned the backing funds to the
        // client, so leaving Submitted entries would cause get_milestone_status
        // to return Submitted on a Cancelled escrow and claim_milestone to fail
        // with InsufficientFunds rather than InvalidStatus.
        for (index, m) in c.milestones.iter().enumerate() {
            if !m.released {
                env.storage()
                    .persistent()
                    .remove(&DataKey::Submitted(id, index as u32));
                env.storage()
                    .persistent()
                    .remove(&DataKey::MilestonePaid(id, index as u32));
            }
        }
        let key = DataKey::Resigned(id);
        env.storage().persistent().set(&key, &true);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);

        // Per-address resignation counter. It lives outside `Outcomes` so
        // existing `Outcomes` entries stay decodable, and outside the per-escrow
        // keys so it survives `compact_escrow`.
        let count_key = DataKey::Resignations(c.freelancer.clone());
        let count: u32 = env
            .storage()
            .persistent()
            .get(&count_key)
            .unwrap_or(0);
        let count = count.checked_add(1).ok_or(EscrowError::ArithmeticOverflow)?;
        env.storage().persistent().set(&count_key, &count);
        env.storage().persistent().extend_ttl(
            &count_key,
            PERSISTENT_TTL_THRESHOLD,
            PERSISTENT_TTL_EXTEND,
        );

        env.events().publish((symbol_short!("resign"), id), refund);
        Ok(())
    }

    /// Number of escrows `freelancer` has resigned from so far (`0` if never).
    ///
    /// - **Storage reads:** `DataKey::Resignations(freelancer)` (persistent).
    /// - **Errors:** None.
    pub fn get_resignations(env: Env, freelancer: Address) -> u32 {
        env.storage()
            .persistent()
            .get(&DataKey::Resignations(freelancer))
            .unwrap_or(0)
    }

    /// Whether an escrow ended through freelancer resignation.
    pub fn was_resigned(env: Env, id: u64) -> bool {
        env.storage()
            .persistent()
            .get(&DataKey::Resigned(id))
            .unwrap_or(false)
    }

    /// Client cancels the agreement and recovers unreleased funds, except the
    /// funds backing milestones the freelancer already submitted: those stay in
    /// escrow, claimable via `claim_milestone` once the review window elapses.
    /// If any funds were held and refunded, cancellations is incremented for the client.
    pub fn cancel_contract(env: Env, id: u64) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CANCEL)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        // Stream escrows pay out only through `withdraw_vested` / `stop_stream`.
        if is_stream(&env, id) {
            return Err(EscrowError::InvalidStatus);
        }
        c.client.require_auth();
        if !matches!(c.status, ContractStatus::Created | ContractStatus::Funded) {
            return Err(EscrowError::InvalidStatus);
        }
        // Funds backing submitted milestones stay in escrow for the freelancer.
        let held = c.funded_amount - c.released_amount;
        // Milestones locked by a scoped dispute stay held the same way.
        let committed = locked_backing(&env, &c)?.min(held);
        let refund = held - committed;
        // Shrinking the funder contributions keeps any later milestone-dispute
        // refund proportional to what is still held in escrow.
        refund_funders_shrink(&env, &c, refund)?;
        c.refunded_amount = refund;
        c.funded_amount = c
            .funded_amount
            .checked_sub(refund)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        transition(&mut c, ContractStatus::Cancelled)?;
        record_closed_at(&env, &c);
        sub_liability(&env, &c.token, refund)?;
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &c.token);
        save(&env, &c);

        // Increment cancellations for client only when funds were held
        if refund > 0 {
            let client_key = DataKey::Outcomes(c.client.clone());
            let mut client_outcomes: Outcomes = env
                .storage()
                .persistent()
                .get(&client_key)
                .unwrap_or_default();
            client_outcomes.cancellations = client_outcomes
                .cancellations
                .checked_add(1)
                .ok_or(EscrowError::ArithmeticOverflow)?;
            env.storage()
                .persistent()
                .set(&client_key, &client_outcomes);
            env.storage().persistent().extend_ttl(
                &client_key,
                PERSISTENT_TTL_THRESHOLD,
                PERSISTENT_TTL_EXTEND,
            );
        }

        events::cancel(&env, &c, refund);
        Ok(())
    }

    /// After completion or dispute resolution the client may rate the freelancer (1..=5) once per contract.
    pub fn issue_reputation(env: Env, id: u64, rating: u32) -> Result<(), EscrowError> {
        // A compacted escrow keeps only an immutable receipt. Compaction of an
        // unrated escrow is blocked until the 30-day grace period has passed,
        // so it cannot be used to block a rating.
        require_not_paused(&env, PAUSE_REPUTATION)?;
        if is_compacted(&env, id) {
            return Err(EscrowError::EscrowCompacted);
        }
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        c.client.require_auth();
        if !matches!(c.status, ContractStatus::Completed | ContractStatus::Resolved) {
            return Err(EscrowError::InvalidStatus);
        }
        if c.reputation_issued {
            return Err(EscrowError::ReputationAlreadyIssued);
        }
        if !(1..=5).contains(&rating) {
            return Err(EscrowError::InvalidRating);
        }
        let weight = c.released_amount;
        if weight < MIN_REPUTATION_VALUE {
            return Err(EscrowError::BelowReputationThreshold);
        }
        let key = DataKey::Reputation(c.freelancer.clone());
        let mut rep: Reputation = env.storage().persistent().get(&key).unwrap_or_default();
        rep.completed_contracts = rep
            .completed_contracts
            .checked_add(1)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        rep.total_rating = rep
            .total_rating
            .checked_add(rating)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        env.storage().persistent().set(&key, &rep);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);

        let wkey = DataKey::WeightedRep(c.freelancer.clone());
        let mut wrep: WeightedReputation =
            env.storage().persistent().get(&wkey).unwrap_or_default();
        wrep.weighted_rating_sum = weight
            .checked_mul(rating as i128)
            .and_then(|w| wrep.weighted_rating_sum.checked_add(w))
            .ok_or(EscrowError::ArithmeticOverflow)?;
        wrep.weight_total = wrep
            .weight_total
            .checked_add(weight)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        wrep.rated_contracts = wrep
            .rated_contracts
            .checked_add(1)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        env.storage().persistent().set(&wkey, &wrep);
        env.storage()
            .persistent()
            .extend_ttl(&wkey, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        let weight_key = DataKey::RatingWeight(id);
        env.storage().persistent().set(&weight_key, &weight);
        env.storage()
            .persistent()
            .extend_ttl(&weight_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);

        let issued_at = env.ledger().timestamp();
        let rating_record = RatingRecord {
            freelancer: c.freelancer.clone(),
            rating,
            issued_at,
            voided: false,
        };
        let rating_key = DataKey::Rating(id);
        env.storage().persistent().set(&rating_key, &rating_record);
        env.storage()
            .persistent()
            .extend_ttl(&rating_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);

        c.reputation_issued = true;
        save(&env, &c);
        events::reputation(&env, &c, rating, &rep, weight);
        Ok(())
    }

    /// After completion or resolution the freelancer may rate the client (1..=5) once per contract.
    pub fn rate_client(env: Env, id: u64, rating: u32) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_REPUTATION)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        c.freelancer.require_auth();
        if !matches!(c.status, ContractStatus::Completed | ContractStatus::Resolved) {
            return Err(EscrowError::InvalidStatus);
        }
        let rated_key = DataKey::ClientRated(id);
        if env
            .storage()
            .persistent()
            .get::<_, bool>(&rated_key)
            .unwrap_or(false)
        {
            return Err(EscrowError::ReputationAlreadyIssued);
        }
        if !(1..=5).contains(&rating) {
            return Err(EscrowError::InvalidRating);
        }
        // Mirror `issue_reputation`: dust escrows must not move client
        // reputation either, otherwise dust jobs could be used to sybil up a
        // client's score.
        if c.released_amount < MIN_REPUTATION_VALUE {
            return Err(EscrowError::BelowReputationThreshold);
        }
        let rep_key = DataKey::ClientReputation(c.client.clone());
        let mut rep: Reputation = env.storage().persistent().get(&rep_key).unwrap_or_default();
        rep.completed_contracts = rep
            .completed_contracts
            .checked_add(1)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        rep.total_rating = rep
            .total_rating
            .checked_add(rating)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        env.storage().persistent().set(&rep_key, &rep);
        env.storage()
            .persistent()
            .extend_ttl(&rep_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        env.storage().persistent().set(&rated_key, &true);
        env.storage()
            .persistent()
            .extend_ttl(&rated_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        let issued_at = env.ledger().timestamp();
        let client_rating_record = ClientRatingRecord {
            client: c.client.clone(),
            rating,
            issued_at,
            voided: false,
        };
        let client_rating_key = DataKey::ClientRating(id);
        env.storage()
            .persistent()
            .set(&client_rating_key, &client_rating_record);
        env.storage().persistent().extend_ttl(
            &client_rating_key,
            PERSISTENT_TTL_THRESHOLD,
            PERSISTENT_TTL_EXTEND,
        );
        events::client_rating(&env, id, c.client.clone(), rating);
        Ok(())
    }

    /// Governance can void fraudulent ratings, reversing their effect and recording an audit trail.
    pub fn void_rating(env: Env, id: u64, reason: Symbol) -> Result<(), EscrowError> {
        require_admin(&env)?;
        require_not_paused(&env, PAUSE_REPUTATION)?;

        let rating_key = DataKey::Rating(id);
        let mut record: RatingRecord = env
            .storage()
            .persistent()
            .get(&rating_key)
            .ok_or(EscrowError::RatingNotFound)?;

        if record.voided {
            return Err(EscrowError::RatingAlreadyVoided);
        }

        let rep_key = DataKey::Reputation(record.freelancer.clone());
        let mut rep: Reputation = env.storage().persistent().get(&rep_key).unwrap_or_default();
        rep.total_rating = rep.total_rating.saturating_sub(record.rating);
        rep.completed_contracts = rep.completed_contracts.saturating_sub(1);
        env.storage().persistent().set(&rep_key, &rep);
        env.storage()
            .persistent()
            .extend_ttl(&rep_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);

        // Reverse the value-weighted contribution as well (ratings issued before
        // weighting existed have no stored weight and nothing to reverse).
        if let Some(weight) = env
            .storage()
            .persistent()
            .get::<_, i128>(&DataKey::RatingWeight(id))
        {
            let wkey = DataKey::WeightedRep(record.freelancer.clone());
            let mut wrep: WeightedReputation =
                env.storage().persistent().get(&wkey).unwrap_or_default();
            let contribution = weight.saturating_mul(record.rating as i128);
            wrep.weighted_rating_sum = wrep.weighted_rating_sum.saturating_sub(contribution).max(0);
            wrep.weight_total = wrep.weight_total.saturating_sub(weight).max(0);
            wrep.rated_contracts = wrep.rated_contracts.saturating_sub(1);
            env.storage().persistent().set(&wkey, &wrep);
            env.storage()
                .persistent()
                .extend_ttl(&wkey, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        }

        record.voided = true;
        env.storage().persistent().set(&rating_key, &record);
        env.storage()
            .persistent()
            .extend_ttl(&rating_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);

        events::rating_voided(
            &env,
            id,
            record.freelancer.clone(),
            record.rating,
            reason,
        );
        Ok(())
    }

    /// Returns the rating record issued for escrow `id`, or `None` if no rating has been issued.
    ///
    /// - **Storage reads:** `DataKey::Rating(id)` (persistent storage).
    /// - **Errors:** None.
    pub fn get_rating(env: Env, id: u64) -> Option<RatingRecord> {
        env.storage().persistent().get(&DataKey::Rating(id))
    }

    /// Governance can void fraudulent client ratings, reversing their effect and recording an audit trail.
    pub fn void_client_rating(env: Env, id: u64, reason: Symbol) -> Result<(), EscrowError> {
        require_admin(&env)?;
        require_not_paused(&env, PAUSE_REPUTATION)?;

        let client_rating_key = DataKey::ClientRating(id);
        let mut record: ClientRatingRecord = env
            .storage()
            .persistent()
            .get(&client_rating_key)
            .ok_or(EscrowError::RatingNotFound)?;

        if record.voided {
            return Err(EscrowError::RatingAlreadyVoided);
        }

        let rep_key = DataKey::ClientReputation(record.client.clone());
        let mut rep: Reputation = env.storage().persistent().get(&rep_key).unwrap_or_default();
        rep.total_rating = rep.total_rating.saturating_sub(record.rating);
        rep.completed_contracts = rep.completed_contracts.saturating_sub(1);
        env.storage().persistent().set(&rep_key, &rep);
        env.storage()
            .persistent()
            .extend_ttl(&rep_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);

        record.voided = true;
        env.storage()
            .persistent()
            .set(&client_rating_key, &record);
        env.storage().persistent().extend_ttl(
            &client_rating_key,
            PERSISTENT_TTL_THRESHOLD,
            PERSISTENT_TTL_EXTEND,
        );

        env.events().publish(
            (symbol_short!("rep_cvoid"), id),
            (record.client, record.rating, reason),
        );
        Ok(())
    }

    /// Returns the client rating record issued for escrow `id`, or `None` if no rating has been issued.
    pub fn get_client_rating(env: Env, id: u64) -> Option<ClientRatingRecord> {
        env.storage()
            .persistent()
            .get(&DataKey::ClientRating(id))
    }

    /// Governance can void fraudulent client ratings, reversing their effect and recording an audit trail.
    pub fn void_client_rating(env: Env, id: u64, reason: Symbol) -> Result<(), EscrowError> {
        require_admin(&env)?;
        require_not_paused(&env, PAUSE_REPUTATION)?;

        let client_rating_key = DataKey::ClientRating(id);
        let mut record: ClientRatingRecord = env
            .storage()
            .persistent()
            .get(&client_rating_key)
            .ok_or(EscrowError::RatingNotFound)?;

        if record.voided {
            return Err(EscrowError::RatingAlreadyVoided);
        }

        let rep_key = DataKey::ClientReputation(record.client.clone());
        let mut rep: Reputation = env.storage().persistent().get(&rep_key).unwrap_or_default();
        rep.total_rating = rep.total_rating.saturating_sub(record.rating);
        rep.completed_contracts = rep.completed_contracts.saturating_sub(1);
        env.storage().persistent().set(&rep_key, &rep);
        env.storage()
            .persistent()
            .extend_ttl(&rep_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);

        record.voided = true;
        env.storage()
            .persistent()
            .set(&client_rating_key, &record);
        env.storage().persistent().extend_ttl(
            &client_rating_key,
            PERSISTENT_TTL_THRESHOLD,
            PERSISTENT_TTL_EXTEND,
        );

        env.events().publish(
            (symbol_short!("rep_cvoid"), id),
            (record.client, record.rating, reason),
        );
        Ok(())
    }

    /// Returns the client rating record issued for escrow `id`, or `None` if no rating has been issued.
    pub fn get_client_rating(env: Env, id: u64) -> Option<ClientRatingRecord> {
        env.storage()
            .persistent()
            .get(&DataKey::ClientRating(id))
    }

    /// Returns the full `EscrowContract` for `id`.
    ///
    /// - **Storage reads:** `DataKey::Receipt(id)` (compaction check), then
    ///   `DataKey::ContractV(id)` falling back to legacy `DataKey::Contract(id)`
    ///   (persistent storage). Read-only; never mutates or migrates storage.
    /// - **Errors:** `EscrowError::EscrowCompacted` if the escrow has been compacted
    ///   into a receipt; `EscrowError::ContractNotFound` if no escrow exists for `id`.
    pub fn get_contract(env: Env, id: u64) -> Result<EscrowContract, EscrowError> {
        load(&env, id)
    }

    /// Eagerly migrates legacy `DataKey::Contract(id)` entries to the versioned
    /// `ContractV` key. Permissionless; at most `MAX_MIGRATE_BATCH` (50) ids per
    /// call (`InvalidAmount` otherwise); already-migrated and unknown ids are
    /// skipped. Returns how many entries were migrated by this call.
    pub fn migrate_escrows(env: Env, ids: Vec<u64>) -> Result<u32, EscrowError> {
        if ids.len() > MAX_MIGRATE_BATCH {
            return Err(EscrowError::InvalidAmount);
        }
        bump_instance(&env);
        let mut migrated: u32 = 0;
        for id in ids.iter() {
            if env.storage().persistent().has(&DataKey::ContractV(id)) {
                continue;
            }
            let legacy: Option<EscrowContract> =
                env.storage().persistent().get(&DataKey::Contract(id));
            if let Some(c) = legacy {
                save(&env, &c);
                migrated += 1;
            }
        }
        if migrated > 0 {
            events::migrated(&env, migrated);
        }
        Ok(migrated)
    }

    /// Extends one escrow's TTL (versioned or legacy key, or its receipt once
    /// compacted) and every per-escrow side entry that exists to
    /// `PERSISTENT_TTL_EXTEND`. Returns `true` if the escrow exists.
    fn extend_one_escrow_ttl(env: &Env, id: u64) -> bool {
        let mut found = extend_if_present(env, &DataKey::ContractV(id));
        found |= extend_if_present(env, &DataKey::Contract(id));
        found |= extend_if_present(env, &DataKey::Receipt(id));
        if !found {
            return false;
        }
        let keys = [
            DataKey::FundBy(id),
            DataKey::Funders(id),
            DataKey::Frozen(id),
            DataKey::Payout(id),
            DataKey::Team(id),
            DataKey::ClosedAt(id),
            DataKey::Sequential(id),
            DataKey::Terms(id),
            DataKey::MilestoneSpecs(id),
            DataKey::DisputeBond(id),
            DataKey::Settlement(id),
            DataKey::DisputeOpenedAt(id),
            DataKey::MilestoneDue(id),
            DataKey::MilestoneDueAck(id),
            DataKey::Evidence(id),
            DataKey::ReviewWindow(id),
            DataKey::EscrowFee(id),
            DataKey::Bonus(id),
            DataKey::Votes(id),
            DataKey::ChangeOrder(id),
            DataKey::ChangeOrderDue(id),
            DataKey::Resigned(id),
            DataKey::Rating(id),
            DataKey::RatingWeight(id),
            DataKey::ClientRated(id),
            DataKey::ClientRating(id),
            DataKey::Stream(id),
            DataKey::StreamCliff(id),
            DataKey::Amendment(id),
            DataKey::AmendNonce(id),
            DataKey::AcceptanceRequired(id),
            DataKey::Accepted(id),
            DataKey::Arbiter(id),
            DataKey::PendingArbiter(id),
        ];
        for key in keys.iter() {
            extend_if_present(env, key);
        }
        if let Ok(c) = load(env, id) {
            for i in 0..c.milestones.len() {
                extend_if_present(&env, &DataKey::MilestoneDispute(id, i));
                extend_if_present(env, &DataKey::Submitted(id, i));
                extend_if_present(env, &DataKey::Delivery(id, i));
                extend_if_present(env, &DataKey::MilestonePaid(id, i));
                extend_if_present(env, &DataKey::MilestoneReclaimed(id, i));
            }
        }
        true
    }

    /// Permissionless keep-alive: extends the escrow entry (versioned or legacy
    /// key, or its receipt once compacted) and every per-escrow side entry that
    /// exists to `PERSISTENT_TTL_EXTEND`. The caller pays the rent extension.
    /// `ContractNotFound` if the escrow does not exist.
    pub fn extend_escrow_ttl(env: Env, id: u64) -> Result<(), EscrowError> {
        if !extend_one_escrow_ttl(&env, id) {
            return Err(EscrowError::ContractNotFound);
        }
        bump_instance(&env);
        Ok(())
    }

    /// Permissionless keep-alive for many escrows in one call. Applies the same
    /// extension as `extend_escrow_ttl` to each id, skips unknown ids instead of
    /// failing, and returns how many escrows were extended. At most
    /// `MAX_MIGRATE_BATCH` (50) ids per call (`InvalidAmount` otherwise).
    pub fn extend_escrows_ttl(env: Env, ids: Vec<u64>) -> Result<u32, EscrowError> {
        if ids.len() > MAX_MIGRATE_BATCH {
            return Err(EscrowError::InvalidAmount);
        }
        let mut extended: u32 = 0;
        for id in ids.iter() {
            if extend_one_escrow_ttl(&env, id) {
                extended += 1;
            }
        }
        if extended > 0 {
            bump_instance(&env);
        }
        Ok(extended)
    }

    /// Permissionless keep-alive for an address's reputation entries
    /// (freelancer, weighted, client and outcome records, bonus totals and the
    /// resignation counter).
    pub fn extend_reputation_ttl(env: Env, freelancer: Address) {
        let keys = [
            DataKey::Reputation(freelancer.clone()),
            DataKey::WeightedRep(freelancer.clone()),
            DataKey::ClientReputation(freelancer.clone()),
            DataKey::Outcomes(freelancer.clone()),
            DataKey::BonusTotal(freelancer.clone()),
            DataKey::Resignations(freelancer),
        ];
        for key in keys.iter() {
            extend_if_present(&env, key);
        }
        bump_instance(&env);
    }

    /// Permissionless keep-alive for a party's escrow index counts, up to
    /// `max_pages` (capped at [`MAX_PARTY_TTL_PAGES`]) client and freelancer
    /// index pages starting at `start_page`, and its open-escrow counter.
    pub fn extend_party_ttl(env: Env, party: Address, start_page: u32, max_pages: u32) {
        extend_if_present(&env, &DataKey::ClientEscrows(party.clone()));
        extend_if_present(&env, &DataKey::FreelancerEscrows(party.clone()));
        extend_if_present(&env, &DataKey::OpenCount(party.clone()));
        let pages = core::cmp::min(max_pages, MAX_PARTY_TTL_PAGES);
        for offset in 0..pages {
            let Some(page) = start_page.checked_add(offset) else {
                break;
            };
            extend_if_present(&env, &DataKey::ClientPage(party.clone(), page));
            extend_if_present(&env, &DataKey::FreelancerPage(party.clone(), page));
        }
        bump_instance(&env);
    }

    /// Returns the number of escrows created by `client`.
    pub fn count_client_escrows(env: Env, client: Address) -> u32 {
        party_index_count(&env, &client, true)
    }

    /// Returns the number of escrows created for `freelancer`.
    pub fn count_freelancer_escrows(env: Env, freelancer: Address) -> u32 {
        party_index_count(&env, &freelancer, false)
    }

    /// Returns up to `limit` escrow ids created by `client`, in creation order.
    ///
    /// `limit` is clamped to [`ESCROW_INDEX_PAGE_SIZE`] (50). A `start` at or
    /// beyond the party's escrow count, or a `limit` of zero, returns an empty
    /// vector. Ids created before this index was deployed are not backfilled.
    pub fn get_client_escrows(env: Env, client: Address, start: u32, limit: u32) -> Vec<u64> {
        read_party_index(&env, &client, start, limit, true)
    }

    /// Returns up to `limit` escrow ids created for `freelancer`, in creation order.
    ///
    /// `limit` is clamped to [`ESCROW_INDEX_PAGE_SIZE`] (50). A `start` at or
    /// beyond the party's escrow count, or a `limit` of zero, returns an empty
    /// vector. Ids created before this index was deployed are not backfilled.
    pub fn get_freelancer_escrows(
        env: Env,
        freelancer: Address,
        start: u32,
        limit: u32,
    ) -> Vec<u64> {
        read_party_index(&env, &freelancer, start, limit, false)
    }

    /// Creates a stream escrow: one milestone of `amount` that vests linearly
    /// from `start` to `end` (`start < end`, `end - start >= 1 hour`, else
    /// `InvalidSchedule`). Same party/amount validation as `create_contract`;
    /// funded with `deposit_funds`. Paid out only via `withdraw_vested` /
    /// `stop_stream` (milestone releases and `cancel_contract` return `InvalidStatus`).
    pub fn create_stream(
        env: Env,
        client: Address,
        freelancer: Address,
        token: Address,
        amount: i128,
        start: u64,
        end: u64,
    ) -> Result<u64, EscrowError> {
        if start >= end || end - start < MIN_STREAM_SECS {
            return Err(EscrowError::InvalidSchedule);
        }
        let amounts = Vec::from_array(&env, [amount]);
        let id = build_escrow(
            env.clone(),
            client,
            freelancer,
            token,
            amounts,
            false,
            DEFAULT_REVIEW_WINDOW_SECS,
        )?;
        save_stream(
            &env,
            id,
            &Stream {
                start,
                end,
                withdrawn: 0,
                stopped_at: None,
            },
        );
        Ok(id)
    }

    /// Creates a stream escrow with an optional cliff. Nothing vests before
    /// `cliff`; from then on vesting follows the linear `start..end` schedule.
    /// Requires `start <= cliff < end` and the usual minimum stream duration.
    pub fn create_stream_with_cliff(
        env: Env,
        client: Address,
        freelancer: Address,
        token: Address,
        amount: i128,
        start: u64,
        cliff: u64,
        end: u64,
    ) -> Result<u64, EscrowError> {
        if start > cliff || cliff >= end {
            return Err(EscrowError::InvalidSchedule);
        }
        let id = Self::create_stream(env.clone(), client, freelancer, token, amount, start, end)?;
        let key = DataKey::StreamCliff(id);
        env.storage().persistent().set(&key, &cliff);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        Ok(id)
    }

    /// Amount vested so far for a stream escrow.
    pub fn vested(env: Env, id: u64) -> Result<i128, EscrowError> {
        let c = load(&env, id)?;
        let stream = load_stream(&env, id).ok_or(EscrowError::ContractNotFound)?;
        Ok(stream_vested(&env, &c, &stream))
    }

    /// Stream schedule of a stream escrow.
    pub fn get_stream(env: Env, id: u64) -> Result<Stream, EscrowError> {
        load_stream(&env, id).ok_or(EscrowError::ContractNotFound)
    }

    /// Freelancer withdraws everything vested but not yet withdrawn from a
    /// `Funded` stream. Once fully vested and withdrawn the milestone is
    /// released and the escrow `Completed`. Emits `("stream_wd", id) -> amount`.
    pub fn withdraw_vested(env: Env, id: u64) -> Result<i128, EscrowError> {
        require_not_paused(&env, PAUSE_RELEASE)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        let mut stream = load_stream(&env, id).ok_or(EscrowError::ContractNotFound)?;
        c.freelancer.require_auth();
        if c.status != ContractStatus::Funded || stream.stopped_at.is_some() {
            return Err(EscrowError::InvalidStatus);
        }
        let vested = stream_vested(&env, &c, &stream);
        let amount = vested
            .checked_sub(stream.withdrawn)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        if amount <= 0 {
            return Err(EscrowError::InvalidAmount);
        }
        pay_out(&env, &c, amount)?;
        c.released_amount = c
            .released_amount
            .checked_add(amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        stream.withdrawn = vested;
        let completed = stream.withdrawn >= c.total_amount;
        if completed {
            let mut m = c.milestones.get(0).unwrap();
            m.released = true;
            c.milestones.set(0, m);
            transition(&mut c, ContractStatus::Completed)?;
            record_closed_at(&env, &c);
        }
        clear_settlement(&env, id);
        sub_liability(&env, &c.token, amount)?;
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &c.token);
        save(&env, &c);
        save_stream(&env, id, &stream);
        env.events()
            .publish((symbol_short!("stream_wd"), id), amount);
        if completed {
            events::completed(&env, &c);
        }
        Ok(amount)
    }

    /// Client stops a `Funded` stream: the freelancer receives what vested but
    /// was not withdrawn, the unvested remainder is refunded to the client
    /// (pro-rata to funders), and the escrow is `Cancelled`. Emits
    /// `("stream_st", id) -> (to_freelancer, to_client)`.
    pub fn stop_stream(env: Env, id: u64) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CANCEL)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        let mut stream = load_stream(&env, id).ok_or(EscrowError::ContractNotFound)?;
        c.client.require_auth();
        if c.status != ContractStatus::Funded || stream.stopped_at.is_some() {
            return Err(EscrowError::InvalidStatus);
        }
        stream.stopped_at = Some(env.ledger().timestamp());
        let vested = stream_vested(&env, &c, &stream);
        let to_freelancer = vested
            .checked_sub(stream.withdrawn)
            .ok_or(EscrowError::ArithmeticOverflow)?
            .max(0);
        let held = c
            .funded_amount
            .checked_sub(c.released_amount)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let to_client = held
            .checked_sub(to_freelancer)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        pay_out(&env, &c, to_freelancer)?;
        refund_funders(&env, &c, to_client)?;
        c.released_amount = c
            .released_amount
            .checked_add(to_freelancer)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        stream.withdrawn = stream
            .withdrawn
            .checked_add(to_freelancer)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        c.refunded_amount = to_client;
        c.funded_amount = c.released_amount;
        transition(&mut c, ContractStatus::Cancelled)?;
        record_closed_at(&env, &c);
        clear_settlement(&env, id);
        sub_liability(&env, &c.token, held)?;
        #[cfg(any(test, debug_assertions))]
        assert_solvent(&env, &c.token);
        save(&env, &c);
        save_stream(&env, id, &stream);
        env.events()
            .publish((symbol_short!("stream_st"), id), (to_freelancer, to_client));
        Ok(())
    }

    /// A party proposes new amounts for the escrow's milestones (same count;
    /// released milestones must keep their amount, else
    /// `MilestoneAlreadyReleased`). Only on `Created` / `Funded` escrows
    /// (not streams). Replaces any pending amendment and returns its nonce.
    /// Emits `("amend_p", id) -> (proposer, nonce)`.
    pub fn propose_amendment(
        env: Env,
        id: u64,
        proposer: Address,
        new_amounts: Vec<i128>,
    ) -> Result<u32, EscrowError> {
        require_not_paused(&env, PAUSE_CREATE)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        proposer.require_auth();
        if proposer != c.client && proposer != c.freelancer {
            return Err(EscrowError::Unauthorized);
        }
        if !matches!(c.status, ContractStatus::Created | ContractStatus::Funded) || is_stream(&env, id) {
            return Err(EscrowError::InvalidStatus);
        }
        check_amendment(&env, &c, &new_amounts)?;
        let nonce_key = DataKey::AmendNonce(id);
        let nonce: u32 = env
            .storage()
            .persistent()
            .get::<_, u32>(&nonce_key)
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        env.storage().persistent().set(&nonce_key, &nonce);
        env.storage()
            .persistent()
            .extend_ttl(&nonce_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        let key = DataKey::Amendment(id);
        env.storage().persistent().set(
            &key,
            &Amendment {
                proposer: proposer.clone(),
                new_amounts,
                nonce,
            },
        );
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        env.events()
            .publish((symbol_short!("amend_p"), id), (proposer, nonce));
        Ok(nonce)
    }

    /// The other party accepts the pending amendment by its `nonce`
    /// (`SettlementMismatch` if none is pending or the nonce differs;
    /// self-acceptance is `Unauthorized`). Applies the new amounts and total:
    /// funds above the new total are refunded to the client (pro-rata to
    /// funders); a larger total returns the escrow to `Created` until topped up.
    /// Emits `("amended", id) -> (old_total, new_total, refunded)`.
    pub fn accept_amendment(env: Env, id: u64, acceptor: Address, nonce: u32) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_CREATE)?;
        let mut c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        acceptor.require_auth();
        if acceptor != c.client && acceptor != c.freelancer {
            return Err(EscrowError::Unauthorized);
        }
        let key = DataKey::Amendment(id);
        let amendment: Amendment = env
            .storage()
            .persistent()
            .get(&key)
            .ok_or(EscrowError::SettlementMismatch)?;
        if acceptor == amendment.proposer {
            return Err(EscrowError::Unauthorized);
        }
        if amendment.nonce != nonce {
            return Err(EscrowError::SettlementMismatch);
        }
        if !matches!(c.status, ContractStatus::Created | ContractStatus::Funded) {
            return Err(EscrowError::InvalidStatus);
        }
        // Re-validate against the current state (releases may have happened).
        let new_total = check_amendment(&env, &c, &amendment.new_amounts)?;
        env.storage().persistent().remove(&key);
        let old_total = c.total_amount;
        for (i, amount) in amendment.new_amounts.iter().enumerate() {
            let mut m = c.milestones.get(i as u32).unwrap();
            m.amount = amount;
            c.milestones.set(i as u32, m);
        }
        c.total_amount = new_total;
        let mut refunded: i128 = 0;
        if c.funded_amount > new_total {
            refunded = c.funded_amount - new_total;
            refund_funders(&env, &c, refunded)?;
            c.funded_amount = new_total;
            c.refunded_amount = c
                .refunded_amount
                .checked_add(refunded)
                .ok_or(EscrowError::ArithmeticOverflow)?;
            sub_liability(&env, &c.token, refunded)?;
        }
        if c.funded_amount < new_total {
            if c.status == ContractStatus::Funded {
                // Dedicated amendment reopen (outside the normal lifecycle
                // machine): Funded -> Created until the top-up arrives.
                c.status = ContractStatus::Created;
            }
            let fund_by = env
                .ledger()
                .timestamp()
                .checked_add(FUNDING_WINDOW_SECS)
                .ok_or(EscrowError::ArithmeticOverflow)?;
            let fund_key = DataKey::FundBy(id);
            env.storage().persistent().set(&fund_key, &fund_by);
            env.storage()
                .persistent()
                .extend_ttl(&fund_key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        } else if c.status == ContractStatus::Created {
            transition(&mut c, ContractStatus::Funded)?;
        }
        if c.milestones.iter().all(|m| m.released) {
            transition(&mut c, ContractStatus::Completed)?;
            record_closed_at(&env, &c);
        }
        clear_settlement(&env, id);
        #[cfg(any(test, debug_assertions))]
        {
            check_invariants(&c);
            assert_solvent(&env, &c.token);
        }
        save(&env, &c);
        env.events()
            .publish((symbol_short!("amended"), id), (old_total, new_total, refunded));
        Ok(())
    }

    /// Pending amendment, if any.
    pub fn get_amendment(env: Env, id: u64) -> Option<Amendment> {
        env.storage().persistent().get(&DataKey::Amendment(id))
    }

    /// Returns a single milestone; `MilestoneNotFound` when out of range.
    pub fn get_milestone(env: Env, id: u64, index: u32) -> Result<Milestone, EscrowError> {
        load(&env, id)?
            .milestones
            .get(index)
            .ok_or(EscrowError::MilestoneNotFound)
    }

    /// Returns the status and derived balances of one escrow. Read-only.
    pub fn get_escrow_summary(env: Env, id: u64) -> Result<EscrowSummary, EscrowError> {
        summarize(&env, &load(&env, id)?)
    }

    /// Returns up to `MAX_SUMMARY_BATCH` summaries; unknown and compacted ids
    /// are skipped and larger batches return `InvalidAmount`. Read-only.
    pub fn get_escrow_summaries(
        env: Env,
        ids: Vec<u64>,
    ) -> Result<Vec<EscrowSummary>, EscrowError> {
        if ids.len() > MAX_SUMMARY_BATCH {
            return Err(EscrowError::InvalidAmount);
        }
        let mut result = Vec::new(&env);
        for id in ids.iter() {
            if let Ok(c) = load(&env, id) {
                if let Ok(summary) = summarize(&env, &c) {
                    result.push_back(summary);
                }
            }
        }
        Ok(result)
    }

    /// Compacts a terminal escrow into a small receipt to reduce storage rent.
    /// Permissionless. `Cancelled` escrows can be compacted at any time;
    /// `Completed` and `Resolved` escrows (which can still be rated) only once
    /// the rating was issued or `THIRTY_DAYS_IN_LEDGERS` after they closed.
    pub fn compact_escrow(env: Env, id: u64) -> Result<(), EscrowError> {
        if is_compacted(&env, id) {
            return Err(EscrowError::NotCompactable);
        }
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        bump_instance(&env);
        let now = u64::from(env.ledger().sequence());
        let closed_at: Option<u64> = env.storage().persistent().get(&DataKey::ClosedAt(id));
        match c.status {
            ContractStatus::Cancelled => {
                // Submitted milestones may still be claimable after a cancel.
                if c.funded_amount != c.released_amount {
                    return Err(EscrowError::NotCompactable);
                }
            }
            ContractStatus::Completed | ContractStatus::Resolved => {
                if !c.reputation_issued {
                    let closed = closed_at.ok_or(EscrowError::NotCompactable)?;
                    let unlock = closed
                        .checked_add(u64::from(THIRTY_DAYS_IN_LEDGERS))
                        .ok_or(EscrowError::ArithmeticOverflow)?;
                    if now < unlock {
                        return Err(EscrowError::NotCompactable);
                    }
                }
            }
            _ => return Err(EscrowError::NotCompactable),
        }

        let milestone_count = c.milestones.len();
        let receipt = EscrowReceipt {
            id: c.id,
            client: c.client,
            freelancer: c.freelancer,
            token: c.token,
            total_amount: c.total_amount,
            released_amount: c.released_amount,
            refunded_amount: c.refunded_amount,
            status: c.status,
            milestone_count: c.milestones.len(),
            closed_at: closed_at.unwrap_or(now),
            reputation_issued: c.reputation_issued,
        };
        let receipt_key = DataKey::Receipt(id);
        env.storage().persistent().set(&receipt_key, &receipt);
        env.storage().persistent().extend_ttl(
            &receipt_key,
            PERSISTENT_TTL_THRESHOLD,
            PERSISTENT_TTL_EXTEND,
        );
        // Reclaim every escrow-scoped side entry. Rating, rating weight,
        // resignation, client-rating flags and client-rating records stay: their
        // read paths (`get_rating`, `void_rating`, `get_client_rating`,
        // `void_client_rating`, `was_resigned`) outlive compaction.
        let side_keys = [
            DataKey::ContractV(id),
            DataKey::Contract(id),
            DataKey::FundBy(id),
            DataKey::Funders(id),
            DataKey::Frozen(id),
            DataKey::Payout(id),
            DataKey::Team(id),
            DataKey::ClosedAt(id),
            DataKey::Sequential(id),
            DataKey::Terms(id),
            DataKey::MilestoneSpecs(id),
            DataKey::DisputeBond(id),
            DataKey::Settlement(id),
            DataKey::ReviewWindow(id),
            DataKey::EscrowFee(id),
            DataKey::Bonus(id),
            DataKey::Votes(id),
            DataKey::ChangeOrder(id),
            DataKey::ChangeOrderDue(id),
            DataKey::Stream(id),
            DataKey::StreamCliff(id),
            DataKey::Amendment(id),
            DataKey::AmendNonce(id),
            DataKey::AcceptanceRequired(id),
            DataKey::Accepted(id),
            DataKey::MilestoneDue(id),
            DataKey::MilestoneDueAck(id),
            DataKey::DisputeOpenedAt(id),
            DataKey::Evidence(id),
            DataKey::Arbiter(id),
            DataKey::PendingArbiter(id),
        ];
        for key in side_keys.iter() {
            env.storage().persistent().remove(key);
        }
        for index in 0..milestone_count {
            env.storage().persistent().remove(&DataKey::Submitted(id, index));
            env.storage().persistent().remove(&DataKey::Delivery(id, index));
            env.storage().persistent().remove(&DataKey::MilestonePaid(id, index));
            env.storage().persistent().remove(&DataKey::MilestoneReclaimed(id, index));
            env.storage().persistent().remove(&DataKey::MilestoneDispute(id, index));
        }
        events::compacted(&env, id);
        Ok(())
    }

    /// Returns the compact receipt for an escrow if it has been compacted.
    pub fn get_receipt(env: Env, id: u64) -> Option<EscrowReceipt> {
        env.storage().persistent().get(&DataKey::Receipt(id))
    }

    /// Returns the total number of escrows created so far (`0` before any escrow is created).
    ///
    /// - **Storage reads:** `DataKey::NextId` (instance storage).
    /// - **Errors:** None.
    pub fn contract_count(env: Env) -> u64 {
        env.storage()
            .instance()
            .get::<_, u64>(&DataKey::NextId)
            .unwrap_or(1)
            - 1
    }

    /// Returns the aggregate `Reputation` (completed contracts and total rating) for
    /// `freelancer`, defaulting to zeroed fields if none is recorded.
    ///
    /// - **Storage reads:** `DataKey::Reputation(freelancer)` (persistent storage).
    /// - **Errors:** None.
    pub fn get_reputation(env: Env, freelancer: Address) -> Reputation {
        env.storage()
            .persistent()
            .get(&DataKey::Reputation(freelancer))
            .unwrap_or_default()
    }

    /// Returns the value-weighted `WeightedReputation` for `freelancer`, defaulting
    /// to zeroed fields if no weighted ratings are recorded.
    ///
    /// - **Storage reads:** `DataKey::WeightedRep(freelancer)` (persistent storage).
    /// - **Errors:** None.
    pub fn get_weighted_reputation(env: Env, freelancer: Address) -> WeightedReputation {
        env.storage()
            .persistent()
            .get(&DataKey::WeightedRep(freelancer))
            .unwrap_or_default()
    }

    /// Value-weighted average rating scaled by 100 (e.g. `437` = 4.37), rounded
    /// half up; `None` when the freelancer has no eligible ratings.
    pub fn get_reputation_score(env: Env, freelancer: Address) -> Option<u32> {
        let w: WeightedReputation = env
            .storage()
            .persistent()
            .get(&DataKey::WeightedRep(freelancer))?;
        reputation_score(w.weighted_rating_sum, w.weight_total)
    }

    /// Grant a role to an account. Admin only; `RoleUnchanged` if already a member.
    pub fn grant_role(env: Env, role: Role, account: Address) -> Result<(), EscrowError> {
        set_role(&env, role, account, true)
    }

    /// Revoke a role from an account. Admin only; `RoleUnchanged` if not a member.
    pub fn revoke_role(env: Env, role: Role, account: Address) -> Result<(), EscrowError> {
        set_role(&env, role, account, false)
    }

    /// Role membership read; the admin implicitly holds every role.
    pub fn has_role(env: Env, role: Role, account: Address) -> bool {
        holds_role(&env, role, &account)
    }

    // ──────────────────────────────────────────────────────────────────────────
    // Upgrade functions
    // ──────────────────────────────────────────────────────────────────────────

    /// Admin schedules a WASM upgrade. The stored hash can only be executed after
    /// `UPGRADE_DELAY_SECS` (48 h) have elapsed, giving users time to react.
    ///
    /// Calling `schedule_upgrade` again while one is pending **resets** the timer
    /// (re-scheduling with the same or a different hash always restarts the delay).
    ///
    /// Event: `("upg_sched",) → (wasm_hash, eta)`
    pub fn schedule_upgrade(env: Env, wasm_hash: BytesN<32>) -> Result<(), EscrowError> {
        require_admin(&env)?;
        if wasm_hash == BytesN::from_array(&env, &[0u8; 32]) {
            return Err(EscrowError::InvalidMetadata);
        }
        let now = env.ledger().timestamp();
        let eta = now
            .checked_add(UPGRADE_DELAY_SECS)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        let pending = PendingUpgrade {
            wasm_hash: wasm_hash.clone(),
            eta,
        };
        env.storage()
            .instance()
            .set(&DataKey::PendingUpgrade, &pending);
        bump_instance(&env);
        events::upgrade_scheduled(&env, &wasm_hash, eta);
        Ok(())
    }

    /// Admin cancels a scheduled upgrade before it executes.
    ///
    /// Fails with `NoPendingUpgrade` if nothing is scheduled.
    ///
    /// Event: `("upg_cncl",) → wasm_hash`
    pub fn cancel_upgrade(env: Env) -> Result<(), EscrowError> {
        require_admin(&env)?;
        let pending: PendingUpgrade = env
            .storage()
            .instance()
            .get(&DataKey::PendingUpgrade)
            .ok_or(EscrowError::NoPendingUpgrade)?;
        env.storage().instance().remove(&DataKey::PendingUpgrade);
        bump_instance(&env);
        events::upgrade_cancelled(&env, &pending.wasm_hash);
        Ok(())
    }

    /// Admin executes a previously scheduled upgrade.
    ///
    /// Fails with:
    /// - `NoPendingUpgrade` — no upgrade has been scheduled (or was already cancelled).
    /// - `UpgradeNotReady`  — the 48-h delay has not yet elapsed.
    ///
    /// On success the contract WASM is replaced, the on-chain version counter is
    /// incremented, the pending record is cleared, and an event is emitted.
    ///
    /// Note: `execute_upgrade` is intentionally allowed while paused so that a
    /// critical security fix can be deployed even when the circuit breaker is active.
    ///
    /// Event: `("upgraded",) → (wasm_hash, new_version)`
    pub fn execute_upgrade(env: Env) -> Result<(), EscrowError> {
        require_admin(&env)?;
        let pending: PendingUpgrade = env
            .storage()
            .instance()
            .get(&DataKey::PendingUpgrade)
            .ok_or(EscrowError::NoPendingUpgrade)?;
        let now = env.ledger().timestamp();
        if now < pending.eta {
            return Err(EscrowError::UpgradeNotReady);
        }
        // Bump version (default 1 → 2 on first upgrade).
        let old_version: u32 = env
            .storage()
            .instance()
            .get::<_, u32>(&DataKey::Version)
            .unwrap_or(1);
        let new_version = old_version
            .checked_add(1)
            .ok_or(EscrowError::ArithmeticOverflow)?;
        env.storage()
            .instance()
            .set(&DataKey::Version, &new_version);
        // Clear the pending record before deploying (re-entrancy safety).
        env.storage().instance().remove(&DataKey::PendingUpgrade);
        bump_instance(&env);
        // Install the new WASM — this replaces the executing contract's code.
        env.deployer()
            .update_current_contract_wasm(pending.wasm_hash.clone());
        events::upgraded(&env, &pending.wasm_hash, new_version);
        Ok(())
    }

    /// Returns the currently scheduled upgrade, or `None` if none is pending.
    pub fn get_pending_upgrade(env: Env) -> Option<PendingUpgrade> {
        env.storage().instance().get(&DataKey::PendingUpgrade)
    }

    /// Returns the current arbiter panel, if one has been set.
    pub fn get_panel(env: Env) -> Option<Panel> {
        env.storage().instance().get(&DataKey::Panel)
    }

    /// Returns the current votes for a disputed escrow (member -> freelancer_bps).
    /// Votes are cleared once the escrow settles.
    pub fn get_votes(env: Env, id: u64) -> Map<Address, u32> {
        env.storage()
            .persistent()
            .get(&DataKey::Votes(id))
            .unwrap_or_else(|| Map::new(&env))
    }

    /// A party to a `Disputed` escrow submits an evidence hash (e.g. of a file
    /// stored off-chain). Gated by `PAUSE_DISPUTE` and freezes; each party may
    /// submit at most `MAX_EVIDENCE_PER_PARTY` (`InvalidAmount` beyond that).
    /// Evidence is cleared when the dispute is settled.
    /// Emits `(1, "evidence", id) -> EvidenceEvent`.
    pub fn submit_evidence(
        env: Env,
        id: u64,
        caller: Address,
        evidence_hash: BytesN<32>,
    ) -> Result<(), EscrowError> {
        require_not_paused(&env, PAUSE_DISPUTE)?;
        let c = load(&env, id)?;
        require_not_frozen(&env, id)?;
        caller.require_auth();
        if caller != c.client && caller != c.freelancer {
            return Err(EscrowError::Unauthorized);
        }
        if c.status != ContractStatus::Disputed {
            return Err(EscrowError::InvalidStatus);
        }
        let key = DataKey::Evidence(id);
        let mut evidence: Vec<(Address, BytesN<32>, u64)> = env
            .storage()
            .persistent()
            .get(&key)
            .unwrap_or_else(|| Vec::new(&env));
        let mut party_count = 0u32;
        for (submitter, _, _) in evidence.iter() {
            if submitter == caller {
                party_count += 1;
            }
        }
        if party_count >= MAX_EVIDENCE_PER_PARTY {
            return Err(EscrowError::InvalidAmount);
        }
        let submitted_at = env.ledger().timestamp();
        evidence.push_back((caller.clone(), evidence_hash.clone(), submitted_at));
        env.storage().persistent().set(&key, &evidence);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERSISTENT_TTL_THRESHOLD, PERSISTENT_TTL_EXTEND);
        bump_instance(&env);
        events::evidence(&env, id, &caller, &evidence_hash, submitted_at);
        Ok(())
    }

    /// Submitted dispute evidence `(submitter, hash, submitted_at)` in
    /// submission order; empty when none was submitted or it was cleared.
    pub fn get_evidence(env: Env, id: u64) -> Vec<(Address, BytesN<32>, u64)> {
        env.storage()
            .persistent()
            .get(&DataKey::Evidence(id))
            .unwrap_or_else(|| Vec::new(&env))
    }

    /// Returns the `(opener, amount)` bond held for a disputed escrow, if any.
    pub fn get_dispute_bond(env: Env, id: u64) -> Option<(Address, i128)> {
        env.storage().persistent().get(&DataKey::DisputeBond(id))
    }

    /// Returns the aggregate `Reputation` accrued by `client` from freelancer ratings,
    /// defaulting to zeroed fields if none is recorded.
    ///
    /// - **Storage reads:** `DataKey::ClientReputation(client)` (persistent storage).
    /// - **Errors:** None.
    pub fn get_client_reputation(env: Env, client: Address) -> Reputation {
        env.storage()
            .persistent()
            .get(&DataKey::ClientReputation(client))
            .unwrap_or_default()
    }

    /// Returns the dispute and cancellation `Outcomes` counters for `addr`, defaulting
    /// to zeroed fields if none are recorded.
    ///
    /// - **Storage reads:** `DataKey::Outcomes(addr)` (persistent storage).
    /// - **Errors:** None.
    pub fn get_outcomes(env: Env, addr: Address) -> Outcomes {
        env.storage()
            .persistent()
            .get(&DataKey::Outcomes(addr))
            .unwrap_or_default()
    }
}

/// Centralised emission of the versioned, structured events.
mod events {
    use super::*;

    fn escrow_topic(name: Symbol, id: u64) -> (u32, Symbol, u64) {
        (EVENT_SCHEMA_V, name, id)
    }

    fn global_topic(name: Symbol) -> (u32, Symbol) {
        (EVENT_SCHEMA_V, name)
    }

    /// Emits `(EVENT_SCHEMA_V, "init")` with the initialized `admin` address.
    ///
    /// Returns `()`; performs no storage reads and cannot fail.
    pub fn evidence(
        env: &Env,
        id: u64,
        submitter: &Address,
        evidence_hash: &BytesN<32>,
        submitted_at: u64,
    ) {
        env.events().publish(
            escrow_topic(symbol_short!("evidence"), id),
            EvidenceEvent {
                submitter: submitter.clone(),
                evidence_hash: evidence_hash.clone(),
                submitted_at,
            },
        );
    }

    pub fn init(env: &Env, admin: &Address) {
        env.events()
            .publish((EVENT_SCHEMA_V, symbol_short!("init")), admin.clone());
    }

    /// Emits `(EVENT_SCHEMA_V, "paused")` with the new `paused` boolean state.
    ///
    /// Returns `()`; performs no storage reads and cannot fail.
    pub fn paused(env: &Env, paused: bool) {
        env.events()
            .publish((EVENT_SCHEMA_V, symbol_short!("paused")), paused);
    }

    /// Emits `(EVENT_SCHEMA_V, "created", c.id)` with a [`CreatedEvent`] payload.
    ///
    /// Returns `()`; performs no storage reads and cannot fail.
    pub fn created(env: &Env, c: &EscrowContract) {
        env.events().publish(
            escrow_topic(symbol_short!("created"), c.id),
            CreatedEvent {
                client: c.client.clone(),
                freelancer: c.freelancer.clone(),
                token: c.token.clone(),
                total: c.total_amount,
                milestone_count: c.milestones.len(),
            },
        );
    }

    /// Emits `(EVENT_SCHEMA_V, "accepted", id)` when the freelancer accepts.
    pub fn accepted(env: &Env, id: u64) {
        env.events().publish(escrow_topic(symbol_short!("accepted"), id), true);
    }

    /// Emits `(EVENT_SCHEMA_V, "deposit", c.id)` with a [`DepositEvent`] payload.
    ///
    /// Returns `()`; performs no storage reads and cannot fail.
    pub fn deposit(env: &Env, c: &EscrowContract, from: &Address, amount: i128) {
        env.events().publish(
            escrow_topic(symbol_short!("deposit"), c.id),
            DepositEvent {
                from: from.clone(),
                amount,
                funded_amount: c.funded_amount,
                status: c.status,
            },
        );
    }

    /// Emits `(EVENT_SCHEMA_V, "release", c.id)` with a [`ReleaseEvent`] payload.
    ///
    /// Returns `()`; performs no storage reads and cannot fail.
    pub fn release(
        env: &Env,
        c: &EscrowContract,
        index: u32,
        amount: i128,
        to: &Address,
        released_amount: i128,
        fee: i128,
    ) {
        env.events().publish(
            escrow_topic(symbol_short!("release"), c.id),
            ReleaseEvent {
                index,
                amount,
                to: to.clone(),
                released_amount,
                status: c.status,
                fee,
            },
        );
    }

    /// Emits `(EVENT_SCHEMA_V, "complete", c.id)` with a [`CompletedEvent`] payload.
    ///
    /// Returns `()`; performs no storage reads and cannot fail.
    pub fn completed(env: &Env, c: &EscrowContract) {
        env.events().publish(
            escrow_topic(symbol_short!("complete"), c.id),
            CompletedEvent {
                released_amount: c.released_amount,
            },
        );
    }

    /// Emits `(EVENT_SCHEMA_V, "dispute", c.id)` with a [`DisputeEvent`] payload.
    ///
    /// Returns `()`; performs no storage reads and cannot fail.
    pub fn dispute(env: &Env, c: &EscrowContract, by: &Address, bond: i128) {
        env.events().publish(
            escrow_topic(symbol_short!("dispute"), c.id),
            DisputeEvent {
                by: by.clone(),
                status: c.status,
                bond,
            },
        );
    }

    /// Emits `(EVENT_SCHEMA_V, "resolved", c.id)` with a [`ResolvedEvent`] payload.
    ///
    /// Returns `()`; performs no storage reads and cannot fail.
    pub fn resolved(
        env: &Env,
        c: &EscrowContract,
        to_freelancer: i128,
        to_client: i128,
        bond_recipient: Option<Address>,
        bond: i128,
    ) {
        env.events().publish(
            escrow_topic(symbol_short!("resolved"), c.id),
            ResolvedEvent {
                to_freelancer,
                to_client,
                status: c.status,
                bond_recipient,
                bond,
            },
        );
    }

    /// Emits `(EVENT_SCHEMA_V, "dsp_tmo", id)` with a [`DisputeTimeoutEvent`]
    /// payload.
    ///
    /// Returns `()`; performs no storage reads and cannot fail.
    pub fn dispute_timeout(env: &Env, id: u64, opened_at: u64, split_bps: u32) {
        env.events().publish(
            escrow_topic(symbol_short!("dsp_tmo"), id),
            DisputeTimeoutEvent {
                opened_at,
                split_bps,
            },
        );
    }

    /// Emits `(EVENT_SCHEMA_V, "mdisp", id)` with a [`MilestoneDisputeEvent`]
    /// payload: one milestone was locked by a scoped dispute.
    pub fn milestone_dispute(
        env: &Env,
        c: &EscrowContract,
        index: u32,
        opener: &Address,
        remaining: i128,
        bond: i128,
    ) {
        env.events().publish(
            escrow_topic(symbol_short!("mdisp"), c.id),
            MilestoneDisputeEvent {
                index,
                opener: opener.clone(),
                remaining,
                bond,
            },
        );
    }

    /// Emits `(EVENT_SCHEMA_V, "mres", id)` with a [`MilestoneResolvedEvent`]
    /// payload: one milestone-scoped dispute was settled.
    pub fn milestone_resolved(
        env: &Env,
        c: &EscrowContract,
        index: u32,
        freelancer_bps: u32,
        to_freelancer: i128,
        to_client: i128,
        bond: i128,
        bond_recipient: &Address,
    ) {
        env.events().publish(
            escrow_topic(symbol_short!("mres"), c.id),
            MilestoneResolvedEvent {
                index,
                freelancer_bps,
                to_freelancer,
                to_client,
                bond,
                bond_recipient: bond_recipient.clone(),
            },
        );
    }

    /// Emits `(EVENT_SCHEMA_V, "cancel", c.id)` with a [`CancelEvent`] payload.
    ///
    /// Returns `()`; performs no storage reads and cannot fail.
    pub fn cancel(env: &Env, c: &EscrowContract, refund: i128) {
        env.events().publish(
            escrow_topic(symbol_short!("cancel"), c.id),
            CancelEvent {
                refund,
                to: c.client.clone(),
                status: c.status,
            },
        );
    }

    /// Emits `(EVENT_SCHEMA_V, "rep", c.id)` with a [`ReputationEvent`] payload.
    ///
    /// Returns `()`; performs no storage reads and cannot fail.
    pub fn reputation(env: &Env, c: &EscrowContract, rating: u32, rep: &Reputation, weight: i128) {
        env.events().publish(
            escrow_topic(symbol_short!("rep"), c.id),
            ReputationEvent {
                freelancer: c.freelancer.clone(),
                rating,
                completed_contracts: rep.completed_contracts,
                total_rating: rep.total_rating,
                weight,
            },
        );
    }

    pub fn submit(env: &Env, id: u64, index: u32, submitted_at: u64) {
        env.events().publish(
            escrow_topic(symbol_short!("submit"), id),
            SubmitEvent {
                index,
                submitted_at,
            },
        );
    }

    pub fn claim(env: &Env, id: u64, index: u32, amount: i128) {
        env.events().publish(
            escrow_topic(symbol_short!("claim"), id),
            ClaimEvent { index, amount },
        );
    }

    /// Emits `(EVENT_SCHEMA_V, "claimable")` with a [`ClaimableEvent`] payload
    /// when a failed payout is recorded as a claimable credit.
    ///
    /// Returns `()`; performs no storage reads and cannot fail.
    pub fn claimable(env: &Env, recipient: &Address, token: &Address, amount: i128) {
        env.events().publish(
            (EVENT_SCHEMA_V, symbol_short!("claimable")),
            ClaimableEvent {
                recipient: recipient.clone(),
                token: token.clone(),
                amount,
            },
        );
    }

    pub fn partial_release(env: &Env, id: u64, index: u32, amount: i128, remaining: i128) {
        env.events().publish(
            escrow_topic(symbol_short!("rel_part"), id),
            PartialReleaseEvent {
                index,
                amount,
                remaining,
            },
        );
    }

    pub fn batch_release(env: &Env, id: u64, count: u32, total: i128) {
        env.events().publish(
            escrow_topic(symbol_short!("rel_batch"), id),
            BatchReleaseEvent { count, total },
        );
    }

    pub fn deliver(env: &Env, id: u64, index: u32, delivery_hash: BytesN<32>) {
        env.events().publish(
            escrow_topic(symbol_short!("deliver"), id),
            DeliverEvent {
                index,
                delivery_hash,
            },
        );
    }

    pub fn bonus(env: &Env, id: u64, amount: i128, cumulative: i128) {
        env.events().publish(
            escrow_topic(symbol_short!("bonus"), id),
            BonusEvent { amount, cumulative },
        );
    }

    pub fn terms(env: &Env, id: u64, terms_hash: BytesN<32>) {
        env.events().publish(
            escrow_topic(symbol_short!("terms"), id),
            TermsEvent { terms_hash },
        );
    }

    pub fn admin_proposed(env: &Env, current: &Address, new_admin: &Address) {
        env.events().publish(
            global_topic(symbol_short!("adm_prop")),
            AdminProposedEvent {
                current: current.clone(),
                new_admin: new_admin.clone(),
            },
        );
    }

    pub fn admin_accepted(env: &Env, old_admin: &Address, new_admin: &Address) {
        env.events().publish(
            global_topic(symbol_short!("adm_acc")),
            AdminAcceptedEvent {
                old_admin: old_admin.clone(),
                new_admin: new_admin.clone(),
            },
        );
    }

    pub fn admin_cancelled(env: &Env, pending: &Address) {
        env.events().publish(
            global_topic(symbol_short!("adm_cncl")),
            AdminCancelledEvent {
                pending: pending.clone(),
            },
        );
    }

    pub fn role_set(env: &Env, role: Role, account: &Address, member: bool) {
        env.events().publish(
            global_topic(symbol_short!("role_set")),
            RoleSetEvent {
                role,
                account: account.clone(),
                member,
            },
        );
    }

    pub fn pause_flags(env: &Env, flags: u32) {
        env.events().publish(
            global_topic(symbol_short!("pause")),
            PauseFlagsEvent { flags },
        );
    }

    pub fn fee_set(env: &Env, fee_bps: u32, treasury: &Address) {
        env.events().publish(
            global_topic(symbol_short!("fee_set")),
            FeeSetEvent {
                fee_bps,
                treasury: treasury.clone(),
            },
        );
    }

    pub fn fee_scheduled(env: &Env, fee_bps: u32, treasury: &Address, eta: u64) {
        env.events().publish(
            global_topic(symbol_short!("fee_sched")),
            FeeScheduledEvent {
                fee_bps,
                treasury: treasury.clone(),
                eta,
            },
        );
    }

    pub fn fee_cancelled(env: &Env, fee_bps: u32, treasury: &Address) {
        env.events().publish(
            global_topic(symbol_short!("fee_cncl")),
            FeeCancelledEvent {
                fee_bps,
                treasury: treasury.clone(),
            },
        );
    }

    pub fn fee_executed(env: &Env, fee_bps: u32, treasury: &Address) {
        env.events().publish(
            global_topic(symbol_short!("fee_exec")),
            FeeExecutedEvent {
                fee_bps,
                treasury: treasury.clone(),
            },
        );
    }

    pub fn max_open_escrows(env: &Env, max: u32) {
        env.events().publish(
            global_topic(symbol_short!("max_open")),
            MaxOpenEscrowsEvent { max },
        );
    }

    pub fn token_allowed(env: &Env, token: &Address, allowed: bool) {
        env.events().publish(
            global_topic(symbol_short!("tok_allow")),
            TokenAllowedEvent {
                token: token.clone(),
                allowed,
            },
        );
    }

    pub fn allowlist_enabled(env: &Env, enabled: bool) {
        env.events().publish(
            global_topic(symbol_short!("allowlist")),
            AllowlistEnabledEvent { enabled },
        );
    }

    pub fn panel(env: &Env, member_count: u32, threshold: u32) {
        env.events().publish(
            global_topic(symbol_short!("panel")),
            PanelEvent {
                member_count,
                threshold,
            },
        );
    }

    pub fn upgrade_scheduled(env: &Env, wasm_hash: &BytesN<32>, eta: u64) {
        env.events().publish(
            global_topic(symbol_short!("upg_sched")),
            UpgradeScheduledEvent {
                wasm_hash: wasm_hash.clone(),
                eta,
            },
        );
    }

    pub fn upgrade_cancelled(env: &Env, wasm_hash: &BytesN<32>) {
        env.events().publish(
            global_topic(symbol_short!("upg_cncl")),
            UpgradeCancelledEvent {
                wasm_hash: wasm_hash.clone(),
            },
        );
    }

    pub fn upgraded(env: &Env, wasm_hash: &BytesN<32>, new_version: u32) {
        env.events().publish(
            global_topic(symbol_short!("upgraded")),
            UpgradedEvent {
                wasm_hash: wasm_hash.clone(),
                new_version,
            },
        );
    }

    pub fn sweep(env: &Env, token: &Address, to: &Address, surplus: i128) {
        env.events().publish(
            global_topic(symbol_short!("sweep")),
            SweepEvent {
                token: token.clone(),
                to: to.clone(),
                surplus,
            },
        );
    }

    /// Emits `(1, "payout", id) -> PayoutAddressEvent { previous, payout }`.
    pub fn payout(env: &Env, id: u64, previous: Address, payout: Address) {
        env.events().publish(
            escrow_topic(symbol_short!("payout"), id),
            PayoutAddressEvent { previous, payout },
        );
    }

    /// Emits `(1, "frozen", id) -> FrozenEvent { reason }`.
    pub fn frozen(env: &Env, id: u64, reason: Symbol) {
        env.events().publish(
            escrow_topic(symbol_short!("frozen"), id),
            FrozenEvent { reason },
        );
    }

    /// Emits `(1, "unfrozen", id) -> UnfrozenEvent { id }`.
    pub fn unfrozen(env: &Env, id: u64) {
        env.events().publish(
            escrow_topic(symbol_short!("unfrozen"), id),
            UnfrozenEvent { id },
        );
    }

    /// Emits `(1, "seq", id) -> SequentialEvent { sequential }`.
    pub fn sequential(env: &Env, id: u64, sequential: bool) {
        env.events().publish(
            escrow_topic(symbol_short!("seq"), id),
            SequentialEvent { sequential },
        );
    }

    /// Emits `(1, "team", id) -> TeamSplitEvent { payees }`.
    pub fn team(env: &Env, id: u64, payees: u32) {
        env.events().publish(
            escrow_topic(symbol_short!("team"), id),
            TeamSplitEvent { payees },
        );
    }

    /// Emits `(1, "voted", id) -> PanelVoteEvent { member, freelancer_bps }`.
    pub fn panel_vote(env: &Env, id: u64, member: Address, freelancer_bps: u32) {
        env.events().publish(
            escrow_topic(symbol_short!("voted"), id),
            PanelVoteEvent {
                member,
                freelancer_bps,
            },
        );
    }

    /// Emits `(1, "vote", id) -> PanelVoteTallyEvent { voter, freelancer_bps }`.
    pub fn panel_vote_tally(env: &Env, id: u64, voter: Address, freelancer_bps: u32) {
        env.events().publish(
            escrow_topic(symbol_short!("vote"), id),
            PanelVoteTallyEvent {
                voter,
                freelancer_bps,
            },
        );
    }

    /// Emits `(1, "chg_prop", id) -> ChangeOrderProposedEvent { added, added_total }`.
    pub fn change_order_proposed(env: &Env, id: u64, added: u32, added_total: i128) {
        env.events().publish(
            escrow_topic(symbol_short!("chg_prop"), id),
            ChangeOrderProposedEvent {
                added,
                added_total,
            },
        );
    }

    /// Emits `(1, "chg_ord", id) -> ChangeOrderAcceptedEvent { added, added_total }`.
    pub fn change_order_accepted(env: &Env, id: u64, added: u32, added_total: i128) {
        env.events().publish(
            escrow_topic(symbol_short!("chg_ord"), id),
            ChangeOrderAcceptedEvent {
                added,
                added_total,
            },
        );
    }

    /// Emits `(1, "chg_rej", id) -> ChangeOrderRejectedEvent { id }`.
    pub fn change_order_rejected(env: &Env, id: u64) {
        env.events().publish(
            escrow_topic(symbol_short!("chg_rej"), id),
            ChangeOrderRejectedEvent { id },
        );
    }

    /// Emits `(1, "m_due", id) -> MilestoneDueEvent { dates }`.
    pub fn milestone_due(env: &Env, id: u64, dates: Vec<u64>) {
        env.events().publish(
            escrow_topic(symbol_short!("m_due"), id),
            MilestoneDueEvent { dates },
        );
    }

    /// Emits `(1, "reclaim", id) -> MilestoneReclaimedEvent { index, refund }`.
    pub fn milestone_reclaimed(env: &Env, id: u64, index: u32, refund: i128) {
        env.events().publish(
            escrow_topic(symbol_short!("reclaim"), id),
            MilestoneReclaimedEvent { index, refund },
        );
    }

    /// Emits `(1, "compact", id) -> CompactedEvent { id }`.
    pub fn compacted(env: &Env, id: u64) {
        env.events().publish(
            escrow_topic(symbol_short!("compact"), id),
            CompactedEvent { id },
        );
    }

    /// Emits `(1, "migrated") -> MigratedEvent { migrated }` (global, no id).
    pub fn migrated(env: &Env, migrated: u32) {
        env.events().publish(
            (EVENT_SCHEMA_V, symbol_short!("migrated")),
            MigratedEvent { migrated },
        );
    }

    /// Emits `(1, "rep_cli", id) -> ClientRatingEvent { client, rating }`.
    pub fn client_rating(env: &Env, id: u64, client: Address, rating: u32) {
        env.events().publish(
            escrow_topic(symbol_short!("rep_cli"), id),
            ClientRatingEvent { client, rating },
        );
    }

    /// Emits `(1, "rep_void", id) -> RatingVoidedEvent { freelancer, rating, reason }`.
    pub fn rating_voided(env: &Env, id: u64, freelancer: Address, rating: u32, reason: Symbol) {
        env.events().publish(
            escrow_topic(symbol_short!("rep_void"), id),
            RatingVoidedEvent {
                freelancer,
                rating,
                reason,
            },
        );
    }
}

#[cfg(test)]
pub mod events;
use events::{EscrowSettledV2, StreamToppedUpV2, EarlyExitApprovedV2};
mod test;
#[cfg(test)]
mod test_golden;
