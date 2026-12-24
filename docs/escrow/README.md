# Escrow Documentation

The Soroban escrow contract is implemented primarily in a single `lib.rs`, with its main behavioral test suite in `test.rs`; event definitions and golden-schema tests sit alongside them. The documents below describe the maintained contract interface, lifecycle, security, storage, and verification.

## Getting started and reference

- [Quickstart](quickstart.md) — Set up and use the escrow contract.
- [Contract reference](contract.md) — Current public entrypoints, semantics, lifecycle, and events.
- [ABI reference](abi-reference.md) — Contract ABI and entrypoint reference.
- [Architecture](architecture.md) — Contract components, flow, and storage overview.
- [Escrow summary and schema versioning](contract-summary-schema-versioning.md) — Summary and receipt structures and schema evolution.
- [Indexer schema](indexer-schema.md) — Data and event guidance for indexers.
- [Migration](migration.md) — Escrow migration behavior and procedures.
- [Upgradeable storage](upgradeable-storage.md) — Storage compatibility and upgrade considerations.

## Lifecycle and settlement

- [Disputes](disputes.md) — Dispute lifecycle, resolution types, and related guidance.
- [Dispute workflow](dispute-workflow.md) — Opening, evidencing, and resolving disputes, including timeouts.
- [Dispute resolution](dispute-resolution.md) — Dispute resolution behavior.
- [Dispute conservation invariant](dispute-conservation-invariant.md) — Balance conservation during dispute resolution.
- [Settlement](settlement.md) — Settlement flows and behavior.
- [Settlement storage](settlement-storage.md) — Settlement-related storage layout.
- [Milestone validation](milestone-validation.md) — Milestone input and validation rules.
- [Milestone schedule](milestone_schedule.md) — Milestone scheduling behavior.
- [Refund implementation](REFUND_IMPLEMENTATION.md) — Refund implementation details.
- [Refund concurrency](refund-concurrency.md) — Refund behavior under concurrent operations.
- [Timeout behavior](timeout-behavior.md) — Contract behavior when deadlines expire.
- [Status transition guardrails](status-transition-guardrails.md) — Constraints on escrow status transitions.
- [Emergency controls](emergency-controls.md) — Pause, emergency, and recovery controls.

## Funding, fees, and accounting

- [Funding accounting](FUNDING_ACCOUNTING.md) — Funding and balance-accounting rules.
- [Per-milestone funding](PER_MILESTONE_FUNDING.md) — Funding rules for individual milestones.
- [Protocol fees](protocol-fees.md) — Protocol fee behavior and accounting.
- [Balance conservation invariant](balance-conservation-invariant.md) — Token balance conservation requirements.
- [Ledger time source](ledger-time-source.md) — How contract time is derived from the ledger.
- [SAC custody](sac-custody.md) — Stellar Asset Contract custody and token transfers.

## Authorization and security

- [Authorization matrix](authorization.md) — Authorities and permissions for state-changing operations.
- [Authorization storage](authorization-storage.md) — Authorization storage layout and TTL policy.
- [Access control](access-control.md) — Access-control enforcement and release caveats.
- [Security overview](SECURITY.md) — Escrow security guidance.
- [Threat model](threat-model.md) — Threats, assumptions, and mitigations.
- [Security analysis](SECURITY_ANALYSIS.md) — Security analysis and findings.
- [Security analysis details](security-analysis.md) — Additional security analysis.
- [Governance security](governance-security.md) — Governance-related security controls.

## Reputation, operations, and verification

- [Reputation](REPUTATION.md) — Reputation behavior and accounting.
- [Reputation errors](reputation-errors.md) — Reputation-related errors.
- [Error catalog](ERROR_CATALOG.md) — Escrow error definitions and conditions.
- [Storage validation](storage-validation.md) — Storage validation rules.
- [Storage TTL](storage-ttl.md) — Storage time-to-live behavior.
- [State persistence](state-persistence.md) — State persistence and restart behavior.
- [Fuzzing](fuzzing.md) — Fuzz-testing approach and coverage.
- [Tests](tests.md) — Test suite scope and execution guidance.
- [Test report](TEST_REPORT.md) — Recorded test results.
- [Performance baselines](performance-baselines.md) — Performance measurements and baselines.
- [Mainnet readiness](mainnet-readiness.md) — Mainnet readiness considerations.
- [Release readiness checklist](release-readiness-checklist.md) — Checklist for release preparation.
