# Escrow Quickstart

This walkthrough uses the deployed escrow interface: create and fund an escrow,
submit work, release payment, and optionally resolve a dispute and issue
reputation. For full interface details, see the
[escrow ABI reference](abi-reference.md).

Commands follow the [`stellar contract invoke` format in the README](../../README.md#deploy).
Replace placeholders with your contract IDs, addresses, and configured Stellar
CLI identities. Amounts are in the token's smallest units; milestone indexes
start at `0`.

## Prerequisites

- Install and configure the Stellar CLI, and have funded client, freelancer,
  and admin identities for the selected network.
- Have a Stellar token contract ID (`<TOKEN_ID>`) and client funds in that
  token. The client must authorize token transfers.
- Build the contract from the repository root:

  ```bash
  cargo build --target wasm32v1-none --release
  ```

## 1. Deploy and initialize

Deploy the WASM and save the returned contract ID as `<CONTRACT_ID>`:

```bash
stellar contract deploy --wasm target/wasm32v1-none/release/escrow.wasm \
  --source <ADMIN_KEY> --network testnet
```

Initialize the new contract once:

```bash
stellar contract invoke --id <CONTRACT_ID> --source <ADMIN_KEY> --network testnet \
  -- initialize --admin <ADMIN_ADDRESS>
```

Expected: deployment returns a contract ID; `initialize` succeeds and emits
`init` with the admin address.

## 2. Create and fund an escrow

For two milestones of 10,000,000 token units each, create the escrow:

```bash
stellar contract invoke --id <CONTRACT_ID> --source <CLIENT_KEY> --network testnet \
  -- create_contract --client <CLIENT_ADDRESS> --freelancer <FREELANCER_ADDRESS> \
  --token <TOKEN_ID> --milestone-amounts '[10000000, 10000000]'
```

Save the returned escrow ID as `<ESCROW_ID>`. Expected: the call emits `created`
with the parties, token, total, and milestone count.

Fund the full 20,000,000 units:

```bash
stellar contract invoke --id <CONTRACT_ID> --source <CLIENT_KEY> --network testnet \
  -- deposit_funds --id <ESCROW_ID> --amount 20000000
```

Expected: the escrow becomes funded and emits `deposit` with the funder,
amount, funded total, and status.

Alternatively, create and fully fund the escrow atomically with one call instead
of the two calls above:

```bash
stellar contract invoke --id <CONTRACT_ID> --source <CLIENT_KEY> --network testnet \
  -- create_and_fund --client <CLIENT_ADDRESS> --freelancer <FREELANCER_ADDRESS> \
  --token <TOKEN_ID> --milestone-amounts '[10000000, 10000000]'
```

Expected: the result is the new escrow ID; events are emitted in order:
`created`, then `deposit`.

## 3. Submit work and release a milestone

After completing milestone `0`, the freelancer submits it:

```bash
stellar contract invoke --id <CONTRACT_ID> --source <FREELANCER_KEY> --network testnet \
  -- submit_milestone --id <ESCROW_ID> --index 0
```

Expected: the milestone becomes submitted and emits `submit` with its index and
submission time.

The client can release the submitted milestone:

```bash
stellar contract invoke --id <CONTRACT_ID> --source <CLIENT_KEY> --network testnet \
  -- release_milestone --id <ESCROW_ID> --index 0
```

Expected: payment is transferred and `release` is emitted with the index,
amount, recipient, released total, status, and fee. Releasing the final
milestone also emits `complete`.

If the client does not release during the review window, the freelancer can
claim after that window has elapsed:

```bash
stellar contract invoke --id <CONTRACT_ID> --source <FREELANCER_KEY> --network testnet \
  -- claim_milestone --id <ESCROW_ID> --index 0
```

Expected: `claim` and `release` events are emitted; claiming the final
milestone also emits `complete`. A claim before the review window ends fails.

Repeat submit and release (or claim) with `--index 1` for the second milestone.

## 4. Optional: open and resolve a dispute

Either party can open a dispute while the escrow has held funds. The opener
must authorize the call and pay the required dispute bond:

```bash
stellar contract invoke --id <CONTRACT_ID> --source <CLIENT_KEY> --network testnet \
  -- open_dispute --id <ESCROW_ID> --caller <CLIENT_ADDRESS>
```

Expected: the escrow enters `Disputed` and emits `dispute` with the opener,
status, and bond.

The admin can resolve it (the admin implicitly has the Resolver role).
`freelancer_bps` is the freelancer's share in basis points, from `0` to
`10000`; `bond_to_opener` chooses who receives the bond:

```bash
stellar contract invoke --id <CONTRACT_ID> --source <ADMIN_KEY> --network testnet \
  -- resolve_dispute --caller <ADMIN_ADDRESS> --id <ESCROW_ID> \
  --freelancer-bps 5000 --bond-to-opener true
```

Expected: the escrow is settled and emits `resolved` with each party's amount,
the final status, bond recipient, and bond amount.

## 5. Issue reputation and inspect the escrow

After the escrow is `Completed` or `Resolved`, the client can rate the
freelancer once, from `1` to `5`:

```bash
stellar contract invoke --id <CONTRACT_ID> --source <CLIENT_KEY> --network testnet \
  -- issue_reputation --id <ESCROW_ID> --rating 5
```

Expected: reputation is recorded and `rep` is emitted with the freelancer,
rating, and updated reputation totals.

Read the current escrow summary at any time:

```bash
stellar contract invoke --id <CONTRACT_ID> --source <CLIENT_KEY> --network testnet \
  -- get_escrow_summary --id <ESCROW_ID>
```

Expected: the command returns the escrow summary; this read-only call emits no
contract event.
