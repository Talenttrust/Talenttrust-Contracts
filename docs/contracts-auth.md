# Contract Authorization and Access Control Rules

> **Moved:** This document has been superseded by the maintained authorization matrix in [`docs/escrow/authorization.md`](escrow/authorization.md).

Refer to [`docs/escrow/authorization.md`](escrow/authorization.md) for the complete, up-to-date authorization reference covering:

- Authority categories (`Admin`, `Pending admin`, `Pauser`, `Resolver`, `Panel member`, `Party`, and `Anyone`)
- Every state-changing entrypoint in `contracts/escrow/src/lib.rs`, its required `require_auth()` signer, pause category, and per-escrow freeze behavior
- Authorization invariants and MockAuth test cross-checks
