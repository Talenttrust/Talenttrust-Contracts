# Escrow Cancellation and Refunds

## Funded cancellation notice

`CANCEL_NOTICE_SECS` is three days. A client starts the notice with
`request_cancel(id)` on a funded, non-stream escrow. `withdraw_cancel_request(id)`
removes the request; making a new request starts a fresh notice.

`cancel_contract(id)` remains immediate for `Created` escrows. For `Funded`
escrows, it returns `NotExpired` if there is no request or if
`now < requested_at + CANCEL_NOTICE_SECS`. Cancellation succeeds at the exact
deadline.

The freelancer may submit milestones during the notice. Funds backing submitted
milestones remain in escrow after cancellation and can still be claimed after
the review window. The other unreleased funds are refunded to their funders
pro-rata.

## Request lifecycle

A successful request emits `(1, "can_req", id)` with
`CancelRequestEvent { requested_at }`. Withdrawing it emits
`(1, "can_wd", id)` with `CancelRequestWithdrawnEvent { requested_at }`.
The request is cleared whenever the escrow leaves `Funded`, including
cancellation, disputes, settlements, emergency withdrawal, and reopening for
additional funding. Any later funding requires a new request.

The request timestamp is stored as `DataKey::CancelRequestedAt(id)`. It is
included in escrow TTL extension and removed during escrow compaction.
