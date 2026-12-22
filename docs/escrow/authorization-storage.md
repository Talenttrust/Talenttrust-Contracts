# Authorization Storage Layout and TTL Policy

> **Moved:** This document has been superseded by the maintained authorization matrix in [`docs/escrow/authorization.md`](authorization.md).

Key authorization storage facts maintained in [`docs/escrow/authorization.md`](authorization.md):

- **Admin & rotation**: `DataKey::Admin` (set once by `initialize`) and `DataKey::PendingAdmin` (managed by `propose_admin`, `accept_admin`, and `cancel_admin_proposal`). Admin rotation is two-step with no contract-enforced timelock.
- **Roles & freeze**: `DataKey::RoleMember(Role::Pauser | Role::Resolver, account)` managed by `grant_role` / `revoke_role`, and per-escrow `DataKey::Frozen(id)` managed by `freeze_escrow` / `unfreeze_escrow`.
- **TTL maintenance**: Persistent entries are extended on write, and anyone may call `extend_escrow_ttl` or `extend_reputation_ttl` to extend rent without authorization.

See [`docs/escrow/authorization.md`](authorization.md) for the complete authorization matrix and invariants.
