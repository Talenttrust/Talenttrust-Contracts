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

In a `Disputed` escrow, the dispute bond is returned to its opener. The escrow
closes as `Cancelled`.
