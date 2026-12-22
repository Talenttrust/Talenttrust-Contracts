# Escrow Milestone Validation

This reference describes the checks performed when creating an escrow and when
paying milestones. The behavior is implemented in `build_escrow` and the
milestone release entrypoints in `contracts/escrow/src/lib.rs`.

## Creation validation

`create_contract`, `create_contract_sequential`, and `create_and_fund` share
`build_escrow`. After loading the administrator, checking that creation is not
paused, and authenticating the client, the builder validates inputs in this
order:

1. **Parties** — The client and freelancer must differ. Neither can be the
   escrow contract address, and the token cannot be the escrow contract
   address. Violations return `InvalidParties`. If either party is the
   administrator, creation returns `AdminCannotBeParty`.
2. **Token allowlist** — When allowlist enforcement is enabled, the token must
   be listed. An unlisted token returns `InvalidParties`.
3. **Open-escrow cap** — The client must have room under the configured
   per-client open-escrow limit. If the limit is reached, creation returns
   `InvalidStatus`; a configured limit of zero means unlimited.
4. **Milestone count** — The list must contain between 1 and
   `MAX_MILESTONES` (inclusive). Otherwise creation returns `InvalidMilestones`.
5. **Amounts** — For each milestone, in list order:
   - An amount less than or equal to zero returns `InvalidAmount`.
   - A positive amount below `MIN_MILESTONE_AMOUNT` returns
     `MilestoneTooSmall`.
   - The running total is checked for arithmetic overflow; overflow returns
     `InvalidAmount`.
   After all milestone amounts pass, a total above `MAX_ESCROW_TOTAL`
   (10^18 stroops) returns `InvalidAmount`. A total equal to the cap is valid.

The order is intentional: for example, an administrator used as a party is
rejected with `AdminCannotBeParty` before an undersized milestone can return
`MilestoneTooSmall`. `EscrowError` is defined in
`contracts/escrow/src/lib.rs`.

## Release-time validation

The client release methods require the release operation not to be paused, a
valid and unfrozen escrow, client authentication, and a non-stream escrow in
`Created` or `Funded` status. Stream escrows use their stream withdrawal
methods instead. The methods then apply the checks below.

### `release_milestone`

- The index must identify a milestone (`MilestoneNotFound`).
- The milestone must not already be released or reclaimed
  (`MilestoneAlreadyReleased`).
- A sequential escrow can release only its first unreleased milestone
  (`OutOfOrder`).
- The method pays the milestone's unpaid remainder, accounting for any prior
  partial payments. The escrow must hold at least that amount
  (`InsufficientFunds`).
- On success, the milestone is marked released, its submission is cleared, and
  the escrow becomes `Completed` when all milestones are released.

This method accepts both pending and submitted milestones.

### `release_partial`

This uses the same access, status, index, already-released, and sequential-order
checks as `release_milestone`. The requested amount must be positive and no
greater than the milestone's unpaid remainder (`InvalidAmount`), and the escrow
must hold enough for that payment (`InsufficientFunds`).

The payment is recorded against the milestone. If it pays the milestone in
full, the milestone is marked released and its submission is cleared;
otherwise, the unpaid remainder stays recorded for a later release.

### `release_milestones`

This method uses the same client access and escrow-status checks. Its list must
contain between 1 and `MAX_MILESTONES` indices (`InvalidMilestones`). Before
paying, it validates the full list:

- Repeated indices return `DuplicateIndex`.
- An out-of-range index returns `MilestoneNotFound`.
- A released or reclaimed milestone returns `MilestoneAlreadyReleased`.
- For sequential escrows, every earlier milestone must already be released or
  included in the batch; otherwise it returns `OutOfOrder`.
- The escrow must hold the total unpaid remainder for all requested milestones
  (`InsufficientFunds`).

The batch is all-or-nothing. Each included milestone is fully released for its
remaining amount, including any balance left after partial payments, and its
submission is cleared.

### `claim_milestone`

The freelancer must authenticate. Claims are allowed for non-stream escrows
with status `Funded` or `Cancelled`; a disputed escrow is not claimable. The
milestone must exist and must not be released or reclaimed. While the escrow is
`Funded`, sequential order applies: only the first unreleased milestone can be
claimed (`OutOfOrder`). After cancellation, the order restriction no longer
applies.

The milestone must have been submitted (`MilestoneNotSubmitted`), and its
review window must have elapsed: the claim is eligible when
`now >= submitted_at + review_window`; earlier attempts return
`ReviewWindowActive`. The escrow must hold enough for the milestone's unpaid
remainder (`InsufficientFunds`). A successful claim pays that remainder,
marks the milestone released, and clears its submission.

## Submitted milestone backing

Submitting a milestone requires the escrow to be `Funded`, the milestone to be
pending (not released, reclaimed, or already submitted), and enough available
funds for its unpaid remainder. Available funds for this check are calculated
as `funded_amount - released_amount - submitted_backing`, where
`submitted_backing` is the unpaid value of all other submitted milestones.
Insufficient available funds return `InsufficientFunds`.

This check prevents new submissions from reusing funds already counted as
backing existing submissions. Release and claim methods separately check that
the escrow's remaining funded balance covers the amount they are paying; a
claim can therefore return `InsufficientFunds` if that balance is no longer
sufficient.

## Relevant `EscrowError` values

| Error | Meaning in these checks |
| --- | --- |
| `InvalidParties` | Invalid party/token address or token not on the enforced allowlist |
| `AdminCannotBeParty` | The administrator is the client or freelancer |
| `InvalidStatus` | Open-escrow cap reached, or release method used in an unsupported escrow status |
| `InvalidMilestones` | Invalid creation milestone count or batch index count |
| `MilestoneTooSmall` | Positive creation amount is below `MIN_MILESTONE_AMOUNT` |
| `InvalidAmount` | Non-positive creation/release amount, amount-total overflow, or total above `MAX_ESCROW_TOTAL` |
| `DuplicateIndex` | A batch repeats a milestone index |
| `MilestoneNotFound` | A release or claim index is out of range |
| `MilestoneAlreadyReleased` | Milestone was released or reclaimed |
| `OutOfOrder` | A sequential escrow release skips an unreleased earlier milestone |
| `InsufficientFunds` | Escrow does not hold enough for the requested payout or submission backing |
| `MilestoneNotSubmitted` | Claim attempted without a submission |
| `ReviewWindowActive` | Claim attempted before the review period elapsed |
