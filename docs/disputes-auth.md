# Disputes Authorization and Access Rules

> **Moved:** This document has been superseded by the maintained authorization matrix in [`docs/escrow/authorization.md`](escrow/authorization.md).

Key dispute authorization rules maintained in [`docs/escrow/authorization.md`](escrow/authorization.md):

- **Opening a dispute** (`open_dispute`): Only the stored `client` or `freelancer` may open a dispute (gated by `PAUSE_DISPUTE` and blocked while the escrow is frozen).
- **Single-resolver settlement** (`resolve_dispute`): Requires `Admin` or `Resolver` role (`grant_role` / `revoke_role`). **Resolver party exclusion:** a resolver or admin who is a party (`client` or `freelancer`) to the escrow is rejected and cannot resolve that dispute. High-value escrows require the panel path instead.
- **Panel voting** (`set_panel`, `vote_resolution`): Only current `Panel.members` (set by `Admin`) may vote, and parties to the escrow cannot vote.
- **Dispute resolution exemptions**: `resolve_dispute` and `vote_resolution` are not pause-gated and remain allowed on frozen escrows.

See [`docs/escrow/authorization.md`](escrow/authorization.md) for the full entrypoint matrix and invariants.
