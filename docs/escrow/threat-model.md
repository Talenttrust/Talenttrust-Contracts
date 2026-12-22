# Escrow Threat Model

This is the canonical threat model for the escrow contract. It describes the
compiled implementation in `contracts/escrow/src/lib.rs`; it does not describe
planned or historical entrypoints.

## Scope and assets

The contract holds settlement tokens, records each escrow's funded, released,
refunded, and disputed amounts, and stores milestone, sponsor, payout, dispute,
reputation, panel, and terminal-receipt data. The primary assets are:

- token balances held by the contract;
- the right of each live escrow and dispute-bond opener to receive tokens;
- contract state that determines who may release, refund, settle, or rate;
- the integrity and availability of persistent storage and its TTLs.

The bound Stellar Asset Contract (SAC), Soroban host authentication, ledger
time, and ledger sequence are external dependencies. Off-chain interfaces,
indexers, private-key custody, and the truth of work evidence are outside the
contract boundary.

## Actors and trust assumptions

- **Admin** is trusted to configure protocol-wide controls, roles, fees, and
  the arbiter panel. The admin key is a single operational trust anchor.
- **Pauser** may be the admin or an address granted the `Pauser` role. A Pauser
  can stop selected operation categories through `set_pause_flags` or all of
  them through `set_paused`; Pauser authority is trusted for availability, not
  for ownership of escrowed funds.
- **Resolver** is a role-holder who may call `resolve_dispute` for an eligible
  low-value disputed escrow. Resolver authorization is not a substitute for
  the accounting checks in settlement.
- **Panel members** are the current members configured by `set_panel`. They
  are trusted to vote independently, but the contract only trusts the required
  M-of-N vote and does not assess their real-world fairness.
- **Client and freelancer** are mutually untrusted parties. Each may control
  its own key and may attempt to obtain more than its agreed share.
- **Sponsors and other funders** may supply deposits through `deposit_from` and
  must be treated as independent claimants for pro-rata refunds.
- **Keepers** are permissionless callers of maintenance paths such as
  `resolve_expired_dispute`, `compact_escrow`, `migrate_escrows`, and
  `extend_escrow_ttl`. They are untrusted and must not be able to change
  ownership merely by calling maintenance functions.

## Security invariants

1. For each token, the contract balance must cover the aggregate liability
   recorded by `add_liability` and `sub_liability`; `assert_solvent` checks this
   invariant in tests and debug builds.
2. A value-moving operation must use `transfer_checked`, which verifies the
   contract's balance delta and rejects fee-on-transfer, rebasing, or
   misreporting behavior with `TransferAmountMismatch`.
3. A milestone, refund, settlement, or emergency exit may not pay more than
   the held amount calculated from `funded_amount`, `released_amount`, and
   `refunded_amount`.
4. Authenticated role checks and lifecycle checks occur before state changes;
   terminal and frozen escrows cannot be treated as live by ordinary callers.

## Threats and mitigations

### Unauthorized calls and role spoofing

An attacker can submit any public invocation and pass arbitrary addresses as
arguments. Every relevant entrypoint authenticates the address it relies on:
`deposit_funds` and `deposit_from` authenticate through `apply_deposit`,
`withdraw_deposit` authenticates the funder, `release_milestone` and
`release_partial` authenticate the client, `open_dispute` authenticates the
caller, `resolve_dispute` authenticates and checks the Resolver role,
`vote_resolution` authenticates and checks current panel membership, and
`set_paused`, `set_pause_flags`, `freeze_escrow`, `unfreeze_escrow`, and
`set_panel` require the admin or the appropriate role. Soroban's
`require_auth` is the trust boundary; passing another address is not proof of
control.

### Token theft, underpayment, and accounting drift

The attacker may use a malicious token or exploit a mismatch between recorded
amounts and actual custody. `transfer_checked` verifies every transfer that
touches the contract. `add_liability` and `sub_liability` update the per-token
liability counter with checked arithmetic, and `assert_solvent` checks that the
contract balance covers it. `deposit_funds`, `deposit_from`,
`withdraw_deposit`, `release_milestone`, `release_partial`, `resolve_dispute`,
`resolve_expired_dispute`, `accept_settlement`, `emergency_withdraw`, and
`sweep_surplus` use these shared paths.

Residual risk: the SAC itself, its issuer, and any token policy remain outside
this contract. A token with unusual semantics can still create availability or
economic risk even though the contract rejects a detectable balance mismatch.

### Over-release, duplicate release, and invalid state transitions

An attacker may retry a payout, choose an invalid milestone, or act after an
escrow is complete. `release_milestone` and `release_partial` check status,
freeze state, milestone existence, release/reclaim flags, sequential ordering,
and available funds. `release_milestones` applies the same constraints to a
batch. `refund_unreleased_milestones`, `reclaim_overdue`, `expire_unfunded`,
`cancel_contract`, `resign`, and the settlement functions enforce their own
allowed statuses and clear or consume the relevant records.

### Dispute abuse and resolver overreach

Only a client or freelancer can open a dispute through `open_dispute`, and it
requires a dispute bond. `resolve_dispute` requires a Resolver, rejects client
or freelancer callers, requires `Disputed` status, validates the split, and
rejects totals at or above `PANEL_THRESHOLD_AMOUNT` with `PanelRequired`.
`resolve_expired_dispute` is permissionless only after `DISPUTE_TIMEOUT_SECS`
and applies the fixed timeout split. Both paths use shared settlement
accounting and return the dispute bond through `transfer_checked`.

Residual risk: a trusted Resolver can choose an unfair valid split for an
eligible low-value dispute. The contract enforces conservation and role
authorization, not adjudicator judgment.

### Panel capture, replacement, and vote replay

For high-value disputes, `set_panel` validates a non-empty unique panel,
threshold bounds, and `PANEL_MAX_MEMBERS`; `vote_resolution` authenticates a
current member, excludes the client and freelancer, counts only current panel
members, and settles only after the threshold agrees. A member may revise its
vote, and `set_panel` may replace the panel during a dispute; votes from
removed members are ignored by `vote_resolution`.

Residual risk: `set_panel` is an admin-controlled replacement mechanism, so a
compromised admin can replace a panel before settlement. The contract does not
provide an independent governance veto or prove panel-member independence.

### Pause abuse, freezing, and availability

`set_paused` and `set_pause_flags` can halt lifecycle categories. Party-facing
mutations call the appropriate pause guard, and `freeze_escrow` blocks
party-initiated mutations for one escrow while leaving admin-controlled
resolution available. These controls protect funds during incidents but can
also create denial of service if the admin or Pauser key is compromised.

The emergency escape is `emergency_withdraw`: after continuous pause for
`EMERGENCY_EXIT_DELAY_SECS`, an authenticated client or freelancer can unwind
an eligible `Created`, `Funded`, or `Disputed` escrow. The pause clock resets
when the pause is cleared, so a Pauser can delay this exit by toggling pause.
That delay is a documented availability risk, not a hidden guarantee.

### Timers, expiry, and keepers

Ledger timestamp is authoritative for `DISPUTE_TIMEOUT_SECS`, settlement
validity, milestone due times, and `EMERGENCY_EXIT_DELAY_SECS`.
`resolve_expired_dispute`, `reclaim_overdue`, `expire_unfunded`, and
`emergency_withdraw` check their deadlines before paying. `extend_escrow_ttl`
is permissionless and only extends existing records; it does not authorize a
payout or alter escrow state. Temporary and persistent records can still
expire if users do not maintain them, so keepers are useful for availability
but are not trusted for correctness.

### Archival and data availability

`compact_escrow` permissionlessly converts an eligible terminal escrow into an
immutable `EscrowReceipt`; `get_receipt` reads that receipt and `get_contract`
returns `EscrowCompacted` for the removed live record. Compaction is restricted
to eligible terminal states and preserves the receipt, while
`extend_escrow_ttl` can extend the receipt and side records.

Residual risk: compaction intentionally removes detailed live state, and TTL
expiry can remove records that are not extended. Indexers and clients must
archive events and receipts; a receipt is not a full replacement for every
historical side key. `migrate_escrows` is permissionless and only copies
legacy records to the versioned key, but operators should verify migration
results before relying on archival reads.

## Known residual risks

- The admin and Pauser trust anchors are not an on-chain multi-party control;
  compromise can stop operations, replace the panel, change configuration, or
  delay emergency exit.
- Resolver and panel decisions can be economically unfair while remaining
  valid under the contract's authorization and conservation rules.
- The SAC and token issuer remain external trust dependencies.
- Off-chain evidence, user-interface representations, indexing, and archival
  are not authenticated by this contract.
- Ledger time is authoritative but does not guarantee that a keeper will call
  a permissionless timeout or maintenance function promptly.
- Approval, fee, and settlement windows are protocol policy; parties may lose
  practical options when they do not act before those windows or TTLs expire.

## Review rule

When implementation changes, update this document from the public functions and
constants in `contracts/escrow/src/lib.rs`. Do not reintroduce names for
removed or planned entrypoints into a threat model.
