# Settlement Authorization Rules

> **Moved:** This document has been superseded by the maintained authorization matrix in [`docs/escrow/authorization.md`](escrow/authorization.md).

Key settlement authorization rules maintained in [`docs/escrow/authorization.md`](escrow/authorization.md):

- **Mutual settlement** (`propose_settlement`, `accept_settlement`, `withdraw_settlement`): Either stored party (`client` or `freelancer`) may propose a split; only the other stored party may accept it by echoing the exact amount, and only the original proposer may withdraw it.
- **Releases and payouts** (`release_milestone`, `release_partial`, `release_milestones`, `claim_milestone`, `withdraw_vested`): Client-signed for milestone releases; freelancer-signed for submitted milestone claims after the review window and for vested stream withdrawals.
- **Cancellation, resignation, and expiry** (`cancel_contract`, `resign`, `expire_unfunded`, `stop_stream`): Client-signed for cancellation and stream stops; freelancer-signed for resignation; permissionless for `expire_unfunded` after the funding deadline.

See [`docs/escrow/authorization.md`](escrow/authorization.md) for the full entrypoint matrix, pause categories, and freeze behavior.
