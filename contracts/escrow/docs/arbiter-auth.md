# Per-Escrow Arbiter Authentication

## Overview

Marketplaces may let the two parties to an escrow name their own trusted arbiter for dispute resolution, without relying on the protocol admin, the global Resolver role, or the arbiter panel.

A per-escrow arbiter takes effect only when **both** parties consent before the escrow is funded, mirroring the window for `set_terms` and `set_milestone_due`.

---

## Lifecycle

### 1. Client proposes an arbiter (`propose_arbiter`)

```
propose_arbiter(env, id, arbiter)
```

- Caller: **client** (requires auth).
- Allowed: escrow is `Created` and `funded_amount == 0`.
- Validation: `arbiter` must not be the contract address, the client, the freelancer, or the admin. Any of these returns `InvalidParties`.
- Effect: stores the arbiter under `DataKey::PendingArbiter(id)`. Replaces any earlier pending proposal.
- Event: `(1, "arb_prop", id) → ArbiterProposedEvent { arbiter, proposed_by }`.

### 2. Freelancer accepts the proposal (`accept_arbiter`)

```
accept_arbiter(env, id)
```

- Caller: **freelancer** (requires auth).
- Allowed: escrow is `Created` and `funded_amount == 0`.
- Precondition: a pending proposal exists (`ChangeOrderNotFound` otherwise).
- Effect: removes `PendingArbiter(id)`, writes `Arbiter(id)`. The arbiter is now **active**.
- Event: `(1, "arb_set", id) → ArbiterSetEvent { arbiter }`.

### 3. Escrow is funded and used normally

After both parties consent, the escrow may be funded and milestones released as usual. The arbiter has no power until a dispute is opened.

### 4. Dispute resolution (`resolve_dispute`)

When a dispute is opened on an escrow that has an active arbiter:

- **Only the named arbiter** may call `resolve_dispute`.
- Admin and accounts holding the `Resolver` role receive `Unauthorized`.
- The `PanelRequired` check is **skipped** — high-value escrows (≥ `PANEL_THRESHOLD_AMOUNT`) can be settled by the arbiter without panel voting.

When no arbiter has been appointed, the existing rules apply unchanged (Resolver/admin, panel check for high-value escrows).

### 5. Panel voting (`vote_resolution`)

`vote_resolution` returns `Unauthorized` for any escrow that has an active per-escrow arbiter. Panel voting is incompatible with the named-arbiter path.

### 6. Timeout and mutual settlement still work

`resolve_expired_dispute` (30-day timeout) and `accept_settlement` (mutual agreement) continue to work for arbiter escrows. Neither requires the arbiter's involvement.

---

## Reading the arbiter

```
get_arbiter(env, id) → Option<Address>
```

Returns the confirmed arbiter for `id`, or `None` if none has been appointed (pending proposals are not returned).

---

## Storage keys

| Key                  | Type      | Description                                   |
|----------------------|-----------|-----------------------------------------------|
| `Arbiter(u64)`       | Persistent | Confirmed arbiter, written by `accept_arbiter` |
| `PendingArbiter(u64)` | Persistent | Pending proposal from the client              |

Both keys are covered by `extend_escrow_ttl` (TTL bumped when present) and are deleted by `compact_escrow` when the escrow is compacted into a receipt.

---

## Events

| Topic                        | Payload                                   | When                       |
|------------------------------|-------------------------------------------|----------------------------|
| `(1, "arb_prop", id)`        | `ArbiterProposedEvent { arbiter, proposed_by }` | Client proposes an arbiter |
| `(1, "arb_set", id)`         | `ArbiterSetEvent { arbiter }`             | Freelancer accepts         |

Schema version `1` matches `EVENT_SCHEMA_V`.

---

## Security notes

- The arbiter is finalized before funding, so neither party can impose an arbiter after money is locked.
- The arbiter cannot be a party (client or freelancer) or the admin — these would remove the neutral-third-party guarantee.
- The arbiter cannot withdraw funds, propose settlements, or perform any action other than calling `resolve_dispute`.
- Once set, the arbiter address is immutable for that escrow — there is no `change_arbiter` path, by design.
- An appointed arbiter can still be bypassed by mutual settlement (`accept_settlement`) or the 30-day timeout (`resolve_expired_dispute`), so funds are never permanently stranded.

---

## Example flow

```
1. create_contract(client, freelancer, token, amounts) → id
2. propose_arbiter(id, trusted_third_party)            # client
3. accept_arbiter(id)                                   # freelancer
4. deposit_funds(id, total)                             # client
# ... work happens ...
5. open_dispute(id, client_or_freelancer)              # either party
6. resolve_dispute(trusted_third_party, id, bps, bond_to_opener)
```
