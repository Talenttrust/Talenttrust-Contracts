# Emergency Controls - Escrow Contract

## Pause flags

`set_pause_flags` configures six independent categories. `PAUSE_ALL` enables all
six, and `set_paused(true)` is equivalent to setting `PAUSE_ALL`. The contract
returns `Paused` when an entrypoint's category is enabled.

| Flag | Gated entrypoints |
|---|---|
| `PAUSE_CREATE` | `create_contract`, `create_and_fund`, `create_contract_sequential`, `create_contract_with_review`, `create_stream`, `set_team_split`, `propose_change_order`, `accept_change_order`, `reject_change_order`, `set_milestone_due`, `set_terms`, `propose_amendment`, `accept_amendment` |
| `PAUSE_DEPOSIT` | `create_and_fund`, `deposit_funds`, `deposit_from`, `withdraw_deposit` |
| `PAUSE_RELEASE` | `set_payout_address`, `submit_milestone`, `claim_milestone`, `release_milestone`, `release_partial`, `release_milestones`, `pay_bonus`, `deliver`, `withdraw_vested` |
| `PAUSE_DISPUTE` | `open_dispute`, `submit_evidence` |
| `PAUSE_CANCEL` | `reclaim_overdue`, `expire_unfunded`, `propose_settlement`, `accept_settlement`, `resign`, `cancel_contract`, `stop_stream` |
| `PAUSE_REPUTATION` | `issue_reputation`, `rate_client`, `void_rating` |

`create_and_fund` is gated by both `PAUSE_CREATE` and `PAUSE_DEPOSIT`.
`set_payout_address` follows `PAUSE_RELEASE` because it changes where future
releases are paid.

## Operations available while paused

These recovery and settlement entrypoints deliberately remain available:

- `resolve_dispute`, `vote_resolution`, and `resolve_expired_dispute`
- `emergency_withdraw`
- Admin rotation: `propose_admin`, `accept_admin`, and `cancel_admin_proposal`
- `execute_upgrade`

`set_paused` and `set_pause_flags` also remain callable so an authorized pauser
can change the pause state. Read-only entrypoints remain available.

## Emergency exit clock and payouts

`get_paused_at` returns the ledger timestamp when the current continuous pause
began. A transition from unpaused to paused starts the clock; fully unpausing
clears it, and pausing again starts a new clock. Changing the nonzero flag mask
does not restart it. After `EMERGENCY_EXIT_DELAY_SECS` (30 days), either escrow
party may call `emergency_withdraw`.

Emergency withdrawal returns the held funds according to escrow status:

| Status | Client/funders receive | Freelancer receives |
|---|---|---|
| `Created` | All held funds | None |
| `Funded` | Funds not backing submitted milestones | Funds backing submitted milestones |
| `Disputed` | Half of held funds, including any rounding remainder | Half of held funds |

## Emergency Exit (`emergency_withdraw`)

After the contract has been paused continuously for `EMERGENCY_EXIT_DELAY_SECS`
(30 days), either the client or the freelancer can unwind a `Created`, `Funded`,
or `Disputed` escrow even while paused or frozen. The escrow ends `Cancelled`,
`("emerg", id) -> (to_client, to_freelancer)` is emitted, any dispute bond is
returned to its opener, and liability is reduced by the released funds.

Payout of `held = funded_amount - released_amount` depends on the escrow kind:

| Escrow state | Freelancer share | Client share | Bookkeeping |
|---|---|---|---|
| `Created` / `Funded`, regular milestones | Unpaid amount backing submitted milestones | Everything else (pro-rata to funders) | Submitted milestones are marked released |
| `Funded`, stream | `stream_vested(...) - stream.withdrawn`, i.e. what vested at exit time but was not withdrawn (as in `stop_stream`) | Unvested remainder (pro-rata to funders) | `stream.stopped_at` is set to freeze vesting and the stream is saved; milestone 0 is marked released if fully vested |
| `Disputed` | `held / 2` | `held - held / 2` (rounding remainder to client) | Unchanged 50/50 split |

Protocol fees (when configured) are deducted from the freelancer share by the
standard payout path; the client share is refunded pro-rata to funders. Because
`submit_milestone` rejects stream escrows, their `submitted_backing` is always 0;
using vesting instead ensures a paused stream still pays the freelancer for work
already vested rather than refunding everything to the client.

In a `Disputed` escrow, the dispute bond is returned to its opener. The escrow
closes as `Cancelled`.
