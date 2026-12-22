# Freelancer acceptance before funding

Escrows created by the current contract require the named freelancer to accept
before anyone can deposit funds. This prevents a client from funding an escrow
and committing terms for a freelancer who has not agreed to the job.

## Standard creation flow

1. The client calls `create_contract` (or `create_contract_with_review`,
   `create_contract_sequential`, or `create_stream`).
2. The freelancer calls `accept_escrow(id)` and authorizes the call.
3. The client can fund with `deposit_funds`, or an authorized sponsor can fund
   with `deposit_from`.

Acceptance is per escrow. `is_accepted(id)` returns whether acceptance has been
recorded. Acceptance is allowed only while the escrow is `Created`; repeating
the call by the freelancer is an idempotent no-op. The first acceptance emits
the versioned `(1, "accepted", id)` event with payload `true`.

`set_terms` remains a client action and does not itself constitute acceptance.
The freelancer's acceptance authorizes funding, not any additional on-chain
interpretation of the terms hash.

## Atomic create-and-fund flow

`create_and_fund` requires authorization from both the client and the named
freelancer. It records acceptance and fully funds the escrow in the same
transaction, emitting the `created`, `accepted`, and `deposit` events. If either
authorization or the funding transfer fails, the transaction does not create a
partially accepted or funded escrow.

## Compatibility

Escrows created before the acceptance marker was introduced have no
`AcceptanceRequired` entry and retain their prior funding behavior. Escrows
created by the current contract carry that marker and cannot be funded until
accepted. The acceptance and requirement records are persistent escrow side
entries: their TTL is extended by `extend_escrow_ttl` and they are removed when
the escrow is compacted.
