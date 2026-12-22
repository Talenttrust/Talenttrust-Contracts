# Storage Authorization and Access Rules

> **Moved:** This document has been superseded by the maintained authorization matrix in [`docs/escrow/authorization.md`](escrow/authorization.md).

Key storage and maintenance authorization rules maintained in [`docs/escrow/authorization.md`](escrow/authorization.md):

- **Stored identity outranks argument identity**: Party-specific entrypoints authorize `EscrowContract.client` or `EscrowContract.freelancer` from storage; argument-based entrypoints authorize the supplied address and validate it against stored state or role membership (`DataKey::Admin`, `DataKey::RoleMember`, `Panel.members`).
- **Permissionless maintenance** (`migrate_escrows`, `extend_escrow_ttl`, `extend_reputation_ttl`, `compact_escrow`): Require no caller signature and are constrained by storage predicates, batch limits, or terminal-state rules. `compact_escrow` is blocked on frozen escrows; the other maintenance entrypoints remain available while frozen or paused.

See [`docs/escrow/authorization.md`](escrow/authorization.md) for the complete matrix.
