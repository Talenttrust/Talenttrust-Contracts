# Milestone Authorization and Access Rules

> **Moved:** This document has been superseded by the maintained authorization matrix in [`docs/escrow/authorization.md`](escrow/authorization.md).

Key milestone authorization rules maintained in [`docs/escrow/authorization.md`](escrow/authorization.md):

- **Freelancer actions** (`submit_milestone`, `claim_milestone`, `deliver`): Require authorization from the stored `freelancer`.
- **Client actions** (`release_milestone`, `release_partial`, `release_milestones`, `pay_bonus`): Require authorization from the stored `client`.
- **Gates**: Milestone release, submission, claim, delivery, and bonus entrypoints are gated by `PAUSE_RELEASE` and blocked when the escrow is frozen.

See [`docs/escrow/authorization.md`](escrow/authorization.md) for the complete entrypoint matrix, preconditions, and MockAuth test cross-checks.
