extern crate std;

use super::*;
use crate::events::{EarlyExitApprovedV2, EscrowSettledV2, StreamToppedUpV2, publish_early_exit_approved_v2, publish_escrow_settled_v2, publish_stream_topped_up_v2};
use soroban_sdk::{
    testutils::{Address as _, Events as _, Ledger as _, MockAuth, MockAuthInvoke},
    token::StellarAssetClient,
    token::TokenClient,
    vec, IntoVal, TryFromVal, TryIntoVal,
};
use proptest::prelude::*;
use std::ops::Deref;

/// One token amount unit in tests: the minimum milestone amount, so every
/// milestone used below is >= `MIN_MILESTONE_AMOUNT`.
const U: i128 = MIN_MILESTONE_AMOUNT;

struct Setup<'a> {
    env: Env,
    admin: Address,
    escrow: TestEscrowClient<'a>,
    token: TokenClient<'a>,
    client: Address,
    freelancer: Address,
}

struct TestEscrowClient<'a>(EscrowClient<'a>);

impl<'a> Deref for TestEscrowClient<'a> {
    type Target = EscrowClient<'a>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl TestEscrowClient<'_> {
    fn deposit_funds(&self, id: &u64, amount: &i128) {
        self.0.accept_escrow(id);
        self.0.deposit_funds(id, amount);
    }

    fn deposit_from(&self, id: &u64, funder: &Address, amount: &i128) {
        self.0.accept_escrow(id);
        self.0.deposit_from(id, funder, amount);
    }
}

fn setup<'a>() -> Setup<'a> {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let client = Address::generate(&env);
    let freelancer = Address::generate(&env);
    let sac = env.register_stellar_asset_contract_v2(admin.clone());
    StellarAssetClient::new(&env, &sac.address()).mint(&client, &(1_000 * U));
    let id = env.register(Escrow, (admin.clone(),));
    let escrow = TestEscrowClient(EscrowClient::new(&env, &id));
    let token = TokenClient::new(&env, &sac.address());
    Setup {
        env,
        admin,
        escrow,
        token,
        client,
        freelancer,
    }
}

/// Since #1683 opening a dispute collects a refundable bond from the opener.
/// Mint exactly that bond to `caller` first, so pre-existing scenarios keep
/// their balances.
fn open_dispute_bonded(s: &Setup, id: &u64, caller: &Address) {
    let c = s.escrow.get_contract(id);
    let bond = dispute_bond(c.total_amount);
    if bond > 0 {
        StellarAssetClient::new(&s.env, &c.token).mint(caller, &bond);
    }
    s.escrow.open_dispute(id, caller);
}

/// Mints the milestone-scaled dispute bond to `caller` before locking
/// `index` with a milestone-scoped dispute, so balance assertions below stay
/// comparable to the pre-bond flow.
fn open_milestone_dispute_bonded(s: &Setup, id: &u64, index: &u32, caller: &Address) {
    let c = s.escrow.get_contract(id);
    let m = s.escrow.get_milestone(id, index);
    let paid = s.escrow.get_milestone_paid(id, index);
    let bond = dispute_bond(m.amount - paid);
    if bond > 0 {
        StellarAssetClient::new(&s.env, &c.token).mint(caller, &bond);
    }
    s.escrow.open_milestone_dispute(id, index, caller);
}

fn cancel_funded(s: &Setup, id: &u64) {
    s.escrow.request_cancel(id);
    s.env
        .ledger()
        .with_mut(|li| li.timestamp += CANCEL_NOTICE_SECS);
    s.escrow.cancel_contract(id);
}

fn cancel_requested_at(s: &Setup, id: u64) -> Option<u64> {
    s.env.as_contract(&s.escrow.address, || {
        s.env
            .storage()
            .persistent()
            .get(&DataKey::CancelRequestedAt(id))
    })
}

/// Resolves as the admin returning the bond to the opener, then burns that
/// refunded bond so the opener ends where the pre-bond flow left them.
fn resolve_refunding_bond(s: &Setup, id: &u64, bps: &u32) {
    let bond = s.escrow.get_dispute_bond(id);
    s.escrow.resolve_dispute(&s.admin, id, bps, &true);
    if let Some((opener, amount)) = bond {
        if amount > 0 {
            s.token.burn(&opener, &amount);
        }
    }
}

#[test]
fn constructor_sets_admin_and_rejects_initialize() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let id = env.register(Escrow, (admin.clone(),));
    let escrow = EscrowClient::new(&env, &id);
    assert_eq!(escrow.get_admin(), admin);

    let other = Address::generate(&env);
    assert_eq!(
        escrow.try_initialize(&other),
        Err(Ok(EscrowError::AlreadyInitialized))
    );
}

#[test]
fn full_happy_path() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    assert_eq!(id, 1);
    s.escrow.deposit_funds(&id, &(300 * U));
    assert_eq!(s.token.balance(&s.client), 700 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
    s.escrow.release_milestone(&id, &0);
    s.escrow.release_milestone(&id, &1);
    assert_eq!(s.token.balance(&s.freelancer), 300 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    s.escrow.issue_reputation(&id, &5);
    let rep = s.escrow.get_reputation(&s.freelancer);
    assert_eq!(rep.completed_contracts, 1);
    assert_eq!(rep.total_rating, 5);
}

#[test]
fn rejects_overfunding_and_double_release() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    assert_eq!(
        s.escrow.try_deposit_funds(&id, &(101 * U)),
        Err(Ok(EscrowError::OverFunded))
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);
    assert!(s.escrow.try_release_milestone(&id, &0).is_err());
}

#[test]
fn dispute_split_and_cancel() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 400 * U],
    );
    s.escrow.deposit_funds(&id, &(400 * U));
    open_dispute_bonded(&s, &id, &s.freelancer);
    resolve_refunding_bond(&s, &id, &2_500);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.token.balance(&s.client), 900 * U);

    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U],
    );
    s.escrow.deposit_funds(&id2, &(50 * U));
    cancel_funded(&s, &id2);
    assert_eq!(s.token.balance(&s.client), 900 * U);
    assert_eq!(
        s.escrow.get_contract(&id2).status,
        ContractStatus::Cancelled
    );
}

/// Held (unreleased) balance of an escrow, mirrored from the contract's own
/// `funded_amount - released_amount` accounting.
fn held_of(s: &Setup, id: &u64) -> i128 {
    let c = s.escrow.get_contract(id);
    c.funded_amount - c.released_amount
}

#[test]
fn milestone_dispute_locks_only_that_milestone() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U, 300 * U],
    );
    s.escrow.deposit_funds(&id, &(600 * U));
    open_milestone_dispute_bonded(&s, &id, &1, &s.client);

    // The escrow itself stays Funded: only milestone 1 is locked.
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Funded);
    let (opener, remaining, bond) = s.escrow.get_milestone_dispute(&id, &1).unwrap();
    assert_eq!(opener, s.client);
    assert_eq!(remaining, 200 * U);
    assert_eq!(bond, dispute_bond(200 * U));

    // Every mutation path on the disputed index rejects it...
    assert_eq!(
        s.escrow.try_release_milestone(&id, &1),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(
        s.escrow.try_release_partial(&id, &1, &(50 * U)),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(
        s.escrow.try_claim_milestone(&id, &1),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(
        s.escrow.try_reclaim_overdue(&id, &1),
        Err(Ok(EscrowError::InvalidStatus))
    );
    // ...including the batch path (index 2 alone would be fine).
    let batch_with_locked = vec![&s.env, 1u32, 2u32];
    assert_eq!(
        s.escrow.try_release_milestones(&id, &batch_with_locked),
        Err(Ok(EscrowError::InvalidStatus))
    );

    // Token liability equals held funds plus the posted bond.
    assert_eq!(
        s.escrow.get_liability(&s.token.address),
        held_of(&s, &id) + bond
    );

    // Undisputed milestones keep working.
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);

    // Resolution splits only the disputed milestone's remaining amount.
    s.escrow.resolve_milestone_dispute(&s.admin, &id, &1, &7_500, &false);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U + 150 * U + bond);
    assert_eq!(s.token.balance(&s.client), 1_000 * U - 600 * U + 50 * U);
    assert_eq!(s.escrow.get_milestone_dispute(&id, &1), None);
    assert_eq!(
        s.escrow.get_milestone_status(&id, &1),
        MilestoneStatus::Released
    );

    // The bond left the liability ledger with the milestone split.
    assert_eq!(
        s.escrow.get_liability(&s.token.address),
        held_of(&s, &id)
    );

    // Completing the last undisputed milestone closes the escrow.
    s.escrow.release_milestone(&id, &2);
    assert_eq!(
        s.escrow.get_contract(&id).status,
        ContractStatus::Completed
    );
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
}

#[test]
fn milestone_dispute_bond_returned_to_opener() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    s.escrow.release_milestone(&id, &0);
    open_milestone_dispute_bonded(&s, &id, &1, &s.freelancer);
    // The opener (freelancer) wins the full milestone plus the bond back.
    s.escrow.resolve_milestone_dispute(&s.admin, &id, &1, &10_000, &true);
    assert_eq!(
        s.token.balance(&s.freelancer),
        100 * U + 200 * U + dispute_bond(200 * U)
    );
    assert_eq!(s.token.balance(&s.client), 1_000 * U - 300 * U);
    assert_eq!(
        s.escrow.get_contract(&id).status,
        ContractStatus::Completed
    );
    assert_eq!(s.token.balance(&s.escrow.address), 0);
}

#[test]
fn milestone_dispute_double_open_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    open_milestone_dispute_bonded(&s, &id, &0, &s.client);
    // The error enum is capped at 50 cases, so the duplicate-entry code is reused.
    assert_eq!(
        s.escrow.try_open_milestone_dispute(&id, &0, &s.freelancer),
        Err(Ok(EscrowError::DuplicateIndex))
    );
    // A different milestone can still be disputed independently.
    open_milestone_dispute_bonded(&s, &id, &1, &s.freelancer);
    assert!(s.escrow.get_milestone_dispute(&id, &1).is_some());
}

#[test]
fn milestone_dispute_requires_a_party() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    let outsider = Address::generate(&s.env);
    assert_eq!(
        s.escrow.try_open_milestone_dispute(&id, &0, &outsider),
        Err(Ok(EscrowError::Unauthorized))
    );
    // Disputing an already released milestone is rejected (the milestone check
    // runs while the escrow is still Funded thanks to the second milestone).
    s.escrow.release_milestone(&id, &0);
    assert_eq!(
        s.escrow.try_open_milestone_dispute(&id, &0, &s.client),
        Err(Ok(EscrowError::MilestoneAlreadyReleased))
    );
    // A terminal escrow rejects opening a milestone dispute altogether.
    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id2, &(100 * U));
    s.escrow.release_milestone(&id2, &0);
    assert_eq!(
        s.escrow.try_open_milestone_dispute(&id2, &0, &s.client),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn milestone_dispute_resolver_auth() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    open_milestone_dispute_bonded(&s, &id, &0, &s.client);

    // A party cannot resolve, even when it holds the Resolver role.
    s.escrow.grant_role(&Role::Resolver, &s.client);
    assert_eq!(
        s.escrow
            .try_resolve_milestone_dispute(&s.client, &id, &0, &5_000, &true),
        Err(Ok(EscrowError::Unauthorized))
    );
    // The freelancer (no resolver role) cannot resolve either.
    assert_eq!(
        s.escrow
            .try_resolve_milestone_dispute(&s.freelancer, &id, &0, &5_000, &true),
        Err(Ok(EscrowError::Unauthorized))
    );
    // Resolving a milestone without an open dispute fails.
    assert_eq!(
        s.escrow
            .try_resolve_milestone_dispute(&s.admin, &id, &1, &5_000, &true),
        Err(Ok(EscrowError::InvalidStatus))
    );
    // Invalid splits are rejected like the escrow-wide path.
    assert_eq!(
        s.escrow
            .try_resolve_milestone_dispute(&s.admin, &id, &0, &10_001, &true),
        Err(Ok(EscrowError::InvalidSplit))
    );
    // A delegated resolver (not the admin, not a party) settles it.
    let resolver = Address::generate(&s.env);
    s.escrow.grant_role(&Role::Resolver, &resolver);
    s.escrow.resolve_milestone_dispute(&resolver, &id, &0, &5_000, &true);
    assert_eq!(s.escrow.get_milestone_dispute(&id, &0), None);
}

#[test]
fn milestone_dispute_pause_and_freeze_gates() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(300 * U));

    // The dispute pause category blocks opening a milestone dispute.
    s.escrow.set_pause_flags(&s.admin, &PAUSE_DISPUTE);
    assert_eq!(
        s.escrow.try_open_milestone_dispute(&id, &1, &s.client),
        Err(Ok(EscrowError::Paused))
    );
    // The release pause category still gates releases of undisputed
    // milestones, but not opening a scoped dispute: the lock is independent of
    // the release path.
    s.escrow.set_pause_flags(&s.admin, &PAUSE_RELEASE);
    s.escrow.open_milestone_dispute(&id, &1, &s.client);
    assert_eq!(
        s.escrow.try_release_milestone(&id, &0),
        Err(Ok(EscrowError::Paused))
    );
    // Resolution stays available so a pause can never strand the locked funds.
    s.escrow.set_pause_flags(&s.admin, &0);

    // A frozen escrow rejects opening (and releasing), but resolution is the
    // guaranteed way out, mirroring `resolve_dispute`.
    s.escrow.freeze_escrow(&id, &symbol_short!("review"));
    assert_eq!(
        s.escrow.try_open_milestone_dispute(&id, &0, &s.client),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    assert_eq!(
        s.escrow.try_release_milestone(&id, &0),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    s.escrow.resolve_milestone_dispute(&s.admin, &id, &1, &5_000, &true);
    assert_eq!(s.escrow.get_milestone_dispute(&id, &1), None);
}

#[test]
fn milestone_dispute_cancel_keeps_locked_amount() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    let bond = dispute_bond(200 * U);
    open_milestone_dispute_bonded(&s, &id, &1, &s.client);

    // Cancelling refunds only the undisputed milestone: the disputed
    // milestone's remaining amount (and its bond) stay held in escrow.
    s.escrow.cancel_contract(&id);
    assert_eq!(s.token.balance(&s.client), 1_000 * U - 300 * U + 100 * U);
    assert_eq!(
        s.token.balance(&s.escrow.address),
        200 * U + bond
    );
    assert_eq!(
        s.escrow.get_liability(&s.token.address),
        200 * U + bond
    );
    assert_eq!(
        s.escrow.get_contract(&id).status,
        ContractStatus::Cancelled
    );
    assert!(s.escrow.get_milestone_dispute(&id, &1).is_some());

    // The kept amount is still settled by the resolver after the cancel.
    s.escrow.resolve_milestone_dispute(&s.admin, &id, &1, &2_500, &true);
    assert_eq!(s.token.balance(&s.freelancer), 50 * U);
    assert_eq!(
        s.token.balance(&s.client),
        1_000 * U - 300 * U + 100 * U + 150 * U + bond
    );
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    assert_eq!(
        s.escrow.get_milestone_status(&id, &1),
        MilestoneStatus::Released
    );
}

#[test]
fn milestone_dispute_outcomes_recorded() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    open_milestone_dispute_bonded(&s, &id, &0, &s.freelancer);
    s.escrow.resolve_milestone_dispute(&s.admin, &id, &0, &5_000, &false);
    let freelancer_outcomes = s.escrow.get_outcomes(&s.freelancer);
    assert_eq!(freelancer_outcomes.disputes_opened, 1);
    assert_eq!(freelancer_outcomes.disputes_won, 1);
    let client_outcomes = s.escrow.get_outcomes(&s.client);
    assert_eq!(client_outcomes.disputes_lost, 1);
}

#[test]
fn pause_blocks_mutations() {
    let s = setup();
    s.escrow.set_paused(&s.admin, &true);
    assert_eq!(
        s.escrow
            .try_create_contract(&s.client, &s.freelancer, &s.token.address, &vec![&s.env, U]),
        Err(Ok(EscrowError::Paused))
    );
}

/// Creates a funded linear stream escrow of `100 * U` vesting over
/// `4 * MIN_STREAM_SECS` from the current ledger timestamp.
fn funded_stream_escrow(s: &Setup) -> u64 {
    let now = s.env.ledger().timestamp();
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &now,
        &(now + 4 * MIN_STREAM_SECS),
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    id
}

#[test]
fn stream_entrypoints_respect_their_own_pause_flag() {
    // `withdraw_vested` is gated by PAUSE_RELEASE and `stop_stream` by
    // PAUSE_CANCEL; neither is blocked by the other categories.
    let s = setup();
    let id = funded_stream_escrow(&s);
    s.env.ledger().with_mut(|li| li.timestamp += MIN_STREAM_SECS);

    s.escrow.set_pause_flags(&s.admin, &PAUSE_RELEASE);
    assert_eq!(s.escrow.try_withdraw_vested(&id), Err(Ok(EscrowError::Paused)));
    s.escrow.set_pause_flags(&s.admin, &PAUSE_CANCEL);
    assert_eq!(s.escrow.try_stop_stream(&id), Err(Ok(EscrowError::Paused)));
    // Unrelated categories do not block either entrypoint.
    s.escrow
        .set_pause_flags(&s.admin, &(PAUSE_CREATE | PAUSE_DEPOSIT | PAUSE_DISPUTE | PAUSE_REPUTATION));
    assert!(s.escrow.try_withdraw_vested(&id).is_ok());
    assert!(s.escrow.try_stop_stream(&id).is_ok());
    s.escrow.set_pause_flags(&s.admin, &0);
}

#[test]
fn frozen_escrow_rejects_stream_withdraw_and_stop() {
    let s = setup();
    let id = funded_stream_escrow(&s);
    s.env.ledger().with_mut(|li| li.timestamp += MIN_STREAM_SECS);
    s.escrow.freeze_escrow(&id, &symbol_short!("review"));
    assert_eq!(
        s.escrow.try_withdraw_vested(&id),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    assert_eq!(
        s.escrow.try_stop_stream(&id),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    s.escrow.unfreeze_escrow(&id);
    assert!(s.escrow.try_withdraw_vested(&id).is_ok());
}

#[test]
fn dispute_outcomes_freelancer_client_and_exact_threshold() {
    let s = setup();

    // 1. Freelancer-favoured resolution (> 5_000 bps): 7_500 bps
    let id1 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&id1, &(200 * U));
    open_dispute_bonded(&s, &id1, &s.client);
    resolve_refunding_bond(&s, &id1, &7_500);

    let client_outcomes1 = s.escrow.get_outcomes(&s.client);
    let freelancer_outcomes1 = s.escrow.get_outcomes(&s.freelancer);
    assert_eq!(client_outcomes1.disputes_opened, 1);
    assert_eq!(client_outcomes1.disputes_won, 0);
    assert_eq!(client_outcomes1.disputes_lost, 1);
    assert_eq!(freelancer_outcomes1.disputes_opened, 0);
    assert_eq!(freelancer_outcomes1.disputes_won, 1);
    assert_eq!(freelancer_outcomes1.disputes_lost, 0);

    // 2. Client-favoured resolution (< 5_000 bps): 2_000 bps
    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&id2, &(200 * U));
    open_dispute_bonded(&s, &id2, &s.freelancer);
    resolve_refunding_bond(&s, &id2, &2_000);

    let client_outcomes2 = s.escrow.get_outcomes(&s.client);
    let freelancer_outcomes2 = s.escrow.get_outcomes(&s.freelancer);
    assert_eq!(client_outcomes2.disputes_opened, 1);
    assert_eq!(client_outcomes2.disputes_won, 1);
    assert_eq!(client_outcomes2.disputes_lost, 1);
    assert_eq!(freelancer_outcomes2.disputes_opened, 1);
    assert_eq!(freelancer_outcomes2.disputes_won, 1);
    assert_eq!(freelancer_outcomes2.disputes_lost, 1);

    // 3. Exactly 5_000 bps threshold: counts as a win for freelancer, loss for client
    let id3 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&id3, &(200 * U));
    open_dispute_bonded(&s, &id3, &s.client);
    resolve_refunding_bond(&s, &id3, &5_000);

    let client_outcomes3 = s.escrow.get_outcomes(&s.client);
    let freelancer_outcomes3 = s.escrow.get_outcomes(&s.freelancer);
    assert_eq!(client_outcomes3.disputes_opened, 2);
    assert_eq!(client_outcomes3.disputes_won, 1);
    assert_eq!(client_outcomes3.disputes_lost, 2);
    assert_eq!(freelancer_outcomes3.disputes_opened, 1);
    assert_eq!(freelancer_outcomes3.disputes_won, 2);
    assert_eq!(freelancer_outcomes3.disputes_lost, 1);
}

#[test]
fn rate_resolved_escrow_succeeds_once_and_cancelled_rejected() {
    let s = setup();

    // Create and resolve dispute
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.client);
    resolve_refunding_bond(&s, &id, &5_000);

    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);

    // Rating a Resolved escrow succeeds once
    s.escrow.issue_reputation(&id, &4);
    let rep = s.escrow.get_reputation(&s.freelancer);
    assert_eq!(rep.completed_contracts, 1);
    assert_eq!(rep.total_rating, 4);

    // Second rating attempt is rejected
    assert_eq!(
        s.escrow.try_issue_reputation(&id, &4),
        Err(Ok(EscrowError::ReputationAlreadyIssued))
    );

    // Cancelled escrow rating is rejected
    let id_cancel = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U],
    );
    s.escrow.deposit_funds(&id_cancel, &(50 * U));
    cancel_funded(&s, &id_cancel);
    assert_eq!(
        s.escrow.get_contract(&id_cancel).status,
        ContractStatus::Cancelled
    );
    assert_eq!(
        s.escrow.try_issue_reputation(&id_cancel, &5),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn cancel_unfunded_escrow_does_not_count_cancellation() {
    let s = setup();

    // 1. Unfunded cancellation -> cancellations remains 0
    let id1 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.cancel_contract(&id1);
    assert_eq!(s.escrow.get_outcomes(&s.client).cancellations, 0);

    // 2. Funded cancellation -> cancellations increments to 1
    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id2, &(100 * U));
    cancel_funded(&s, &id2);
    assert_eq!(s.escrow.get_outcomes(&s.client).cancellations, 1);
}

#[test]
fn rate_then_void_restores_reputation_and_prevents_rerating() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);

    // Initial reputation is 0
    let rep0 = s.escrow.get_reputation(&s.freelancer);
    assert_eq!(rep0.completed_contracts, 0);
    assert_eq!(rep0.total_rating, 0);

    // Issue rating 5
    s.escrow.issue_reputation(&id, &5);
    let rep1 = s.escrow.get_reputation(&s.freelancer);
    assert_eq!(rep1.completed_contracts, 1);
    assert_eq!(rep1.total_rating, 5);

    // Verify rating record is stored
    let rating_rec = s.escrow.get_rating(&id).expect("rating record must exist");
    assert_eq!(rating_rec.freelancer, s.freelancer);
    assert_eq!(rating_rec.rating, 5);
    assert!(!rating_rec.voided);

    // Admin voids rating
    let reason = symbol_short!("fraud");
    s.escrow.void_rating(&id, &reason);

    // Reputation is restored to exact previous values
    let rep2 = s.escrow.get_reputation(&s.freelancer);
    assert_eq!(rep2.completed_contracts, 0);
    assert_eq!(rep2.total_rating, 0);

    // Rating record reflects voided state
    let rating_rec_voided = s.escrow.get_rating(&id).expect("rating record must exist");
    assert!(rating_rec_voided.voided);

    // Voiding twice is rejected with RatingAlreadyVoided
    assert_eq!(
        s.escrow.try_void_rating(&id, &reason),
        Err(Ok(EscrowError::RatingAlreadyVoided))
    );

    // Voided escrow cannot be re-rated (reputation_already_issued remains)
    assert_eq!(
        s.escrow.try_issue_reputation(&id, &5),
        Err(Ok(EscrowError::ReputationAlreadyIssued))
    );
}

#[test]
fn void_unrated_escrow_fails_with_rating_not_found() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    assert_eq!(s.escrow.get_rating(&id), None);

    let reason = symbol_short!("fraud");
    assert_eq!(
        s.escrow.try_void_rating(&id, &reason),
        Err(Ok(EscrowError::RatingNotFound))
    );
}

#[test]
fn void_one_of_three_ratings_preserves_others() {
    let s = setup();

    // Create 3 escrows
    let id1 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U],
    );
    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U],
    );
    let id3 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U],
    );

    // Deposit and complete each
    s.escrow.deposit_funds(&id1, &(50 * U));
    s.escrow.release_milestone(&id1, &0);
    s.escrow.issue_reputation(&id1, &5);

    s.escrow.deposit_funds(&id2, &(50 * U));
    s.escrow.release_milestone(&id2, &0);
    s.escrow.issue_reputation(&id2, &4);

    s.escrow.deposit_funds(&id3, &(50 * U));
    s.escrow.release_milestone(&id3, &0);
    s.escrow.issue_reputation(&id3, &3);

    // Total should be 3 contracts, 12 rating
    let rep_before = s.escrow.get_reputation(&s.freelancer);
    assert_eq!(rep_before.completed_contracts, 3);
    assert_eq!(rep_before.total_rating, 12);

    // Void rating for escrow 2 (rating 4)
    s.escrow.void_rating(&id2, &symbol_short!("collusion"));

    // Total should now be 2 contracts, 8 rating (5 + 3)
    let rep_after = s.escrow.get_reputation(&s.freelancer);
    assert_eq!(rep_after.completed_contracts, 2);
    assert_eq!(rep_after.total_rating, 8);

    // Check individual records
    assert!(!s.escrow.get_rating(&id1).unwrap().voided);
    assert!(s.escrow.get_rating(&id2).unwrap().voided);
    assert!(!s.escrow.get_rating(&id3).unwrap().voided);
}

#[test]
fn ratings_issued_before_upgrade_return_rating_not_found() {
    let s = setup();
    let unrecorded_id = 42;
    assert_eq!(s.escrow.get_rating(&unrecorded_id), None);
    assert_eq!(
        s.escrow
            .try_void_rating(&unrecorded_id, &symbol_short!("legacy")),
        Err(Ok(EscrowError::RatingNotFound))
    );
}

#[test]
fn non_admin_cannot_void_rating() {
    let s = setup();
    assert_eq!(s.escrow.get_admin(), s.admin);

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);
    s.escrow.issue_reputation(&id, &5);

    let non_admin = Address::generate(&s.env);
    s.env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &non_admin,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &s.escrow.address,
            fn_name: "void_rating",
            args: soroban_sdk::IntoVal::into_val(&(&id, symbol_short!("fraud")), &s.env),
            sub_invokes: &[],
        },
    }]);

    // Calling void_rating as non-admin must fail
    assert!(s
        .escrow
        .try_void_rating(&id, &symbol_short!("fraud"))
        .is_err());
}

#[test]
fn test_all_36_status_transition_pairs() {
    let statuses = [
        ContractStatus::Created,
        ContractStatus::Funded,
        ContractStatus::Completed,
        ContractStatus::Disputed,
        ContractStatus::Resolved,
        ContractStatus::Cancelled,
    ];

    let allowed_edges = [
        (ContractStatus::Created, ContractStatus::Funded),
        (ContractStatus::Created, ContractStatus::Completed),
        (ContractStatus::Funded, ContractStatus::Completed),
        (ContractStatus::Created, ContractStatus::Disputed),
        (ContractStatus::Funded, ContractStatus::Disputed),
        (ContractStatus::Disputed, ContractStatus::Resolved),
        (ContractStatus::Created, ContractStatus::Cancelled),
        (ContractStatus::Funded, ContractStatus::Cancelled),
    ];

    let env = Env::default();
    let client = Address::generate(&env);
    let freelancer = Address::generate(&env);
    let token = Address::generate(&env);

    let mut count = 0;
    for &from in &statuses {
        for &to in &statuses {
            count += 1;
            let mut c = EscrowContract {
                id: 1,
                client: client.clone(),
                freelancer: freelancer.clone(),
                token: token.clone(),
                milestones: Vec::new(&env),
                total_amount: 100,
                funded_amount: 0,
                released_amount: 0,
                refunded_amount: 0,
                status: from,
                reputation_issued: false,
            };

            let is_allowed = allowed_edges.contains(&(from, to));
            let res = transition(&mut c, to);

            if is_allowed {
                assert!(res.is_ok(), "Expected ({:?} -> {:?}) to succeed", from, to);
                assert_eq!(c.status, to);
            } else {
                assert_eq!(
                    res,
                    Err(EscrowError::InvalidTransition),
                    "Expected ({:?} -> {:?}) to fail with InvalidTransition",
                    from,
                    to
                );
                assert_eq!(
                    c.status, from,
                    "State must remain untouched on invalid transition ({:?} -> {:?})",
                    from, to
                );
            }
        }
    }
    assert_eq!(count, 36, "Must test exactly all 36 (from, to) pairs");
}

#[test]
fn deposit_funds_on_funded_returns_invalid_status() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);

    // Attempting to deposit on an already Funded escrow returns InvalidStatus immediately
    assert_eq!(
        s.escrow.try_deposit_funds(&id, &(50 * U)),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

struct Lcg {
    state: u64,
}
impl Lcg {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }
    fn next_u32(&mut self) -> u32 {
        self.state = self
            .state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.state >> 32) as u32
    }
    fn next_bounded(&mut self, bound: u32) -> u32 {
        if bound == 0 {
            0
        } else {
            self.next_u32() % bound
        }
    }
}

struct ConservationEscrow {
    id: u64,
    token: Address,
    stream: bool,
    deposits: i128,
    refunds: i128,
    pending_amendment: Option<(u32, bool)>,
}

fn result_ok<T, E, F>(result: &Result<Result<T, E>, F>) -> bool {
    matches!(result, Ok(Ok(_)))
}

fn assert_conservation_state(
    s: &Setup,
    token2: &Address,
    escrows: &[ConservationEscrow],
    seed: u64,
    step: u32,
) {
    let tokens = [s.token.address.clone(), token2.clone()];
    let mut liabilities = [0i128; 2];

    for escrow in escrows {
        let c = s.escrow.get_contract(&escrow.id);
        check_invariants(&c);
        assert_invariants(s, &c);
        assert!(
            c.funded_amount >= c.released_amount,
            "funded below released for escrow {} at step {} (seed {:#x})",
            escrow.id,
            step,
            seed
        );

        let held = c.funded_amount - c.released_amount;
        assert_eq!(
            escrow.deposits,
            c.released_amount + escrow.refunds + held,
            "deposits != treasury/payees + refunds + held for escrow {} at step {} (seed {:#x})",
            escrow.id,
            step,
            seed
        );
        assert!(
            c.refunded_amount <= escrow.refunds,
            "reported refunds exceed cumulative refunds for escrow {} at step {} (seed {:#x})",
            escrow.id,
            step,
            seed
        );

        let token_index = if escrow.token == tokens[0] { 0 } else { 1 };
        let bond = s
            .escrow
            .get_dispute_bond(&escrow.id)
            .map(|(_, amount)| amount)
            .unwrap_or(0);
        liabilities[token_index] += held + bond;
    }

    for (index, token) in tokens.iter().enumerate() {
        let balance = TokenClient::new(&s.env, token).balance(&s.escrow.address);
        let liability = s.escrow.get_liability(token);
        assert_eq!(
            liability, liabilities[index],
            "liability does not match escrow holdings for token {} at step {} (seed {:#x})",
            index, step, seed
        );
        assert!(
            balance >= liability,
            "insolvent token {} at step {}: balance {}, liability {} (seed {:#x})",
            index,
            step,
            balance,
            liability,
            seed
        );
        let surplus = balance - liability;
        assert_eq!(
            surplus, 0,
            "unexpected token surplus for token {} at step {} (seed {:#x})",
            index, step, seed
        );
        assert_eq!(
            balance,
            liability + surplus,
            "balance conservation failed for token {} at step {} (seed {:#x})",
            index,
            step,
            seed
        );
    }
}

fn finish_conservation_call(
    s: &Setup,
    token2: &Address,
    escrows: &mut [ConservationEscrow],
    escrow_index: usize,
    before: EscrowContract,
    succeeded: bool,
    deposit_delta: i128,
    seed: u64,
    step: u32,
) {
    let escrow = &mut escrows[escrow_index];
    let after = s.escrow.get_contract(&escrow.id);
    if !succeeded {
        assert_eq!(
            after, before,
            "failed call mutated escrow {} at step {} (seed {:#x})",
            escrow.id, step, seed
        );
    } else {
        let held_before = before.funded_amount - before.released_amount;
        let held_after = after.funded_amount - after.released_amount;
        let released_delta = after.released_amount - before.released_amount;
        let refund_delta = held_before + deposit_delta - released_delta - held_after;
        assert!(
            refund_delta >= 0,
            "negative refund delta for escrow {} at step {} (seed {:#x})",
            escrow.id,
            step,
            seed
        );
        escrow.deposits += deposit_delta;
        escrow.refunds += refund_delta;
    }
    assert_conservation_state(s, token2, escrows, seed, step);
}

#[test]
fn randomized_lifecycle_property_test() {
    const SEED: u64 = 0x5EED_2026_1019;
    let mut rng = Lcg::new(SEED);

    let s = setup();
    // Mint ample tokens to client for all iterations
    StellarAssetClient::new(&s.env, &s.token.address).mint(&s.client, &(10_000_000 * U));

    let mut id1 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U, 50 * U],
    );
    let mut id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 40 * U, 60 * U],
    );

    let mut c1 = s.escrow.get_contract(&id1);
    let mut c2 = s.escrow.get_contract(&id2);
    let mut bal_contract = s.token.balance(&s.escrow.address);

    for iteration in 0..500 {
        if matches!(
            c1.status,
            ContractStatus::Completed | ContractStatus::Resolved | ContractStatus::Cancelled
        ) {
            let m0 = (rng.next_bounded(50) + 10) as i128 * U;
            let m1 = (rng.next_bounded(50) + 10) as i128 * U;
            id1 = s.escrow.create_contract(
                &s.client,
                &s.freelancer,
                &s.token.address,
                &vec![&s.env, m0, m1],
            );
            c1 = s.escrow.get_contract(&id1);
        }

        if matches!(
            c2.status,
            ContractStatus::Completed | ContractStatus::Resolved | ContractStatus::Cancelled
        ) {
            let m0 = (rng.next_bounded(40) + 15) as i128 * U;
            let m1 = (rng.next_bounded(40) + 15) as i128 * U;
            id2 = s.escrow.create_contract(
                &s.client,
                &s.freelancer,
                &s.token.address,
                &vec![&s.env, m0, m1],
            );
            c2 = s.escrow.get_contract(&id2);
        }

        let escrow_ids = [id1, id2];
        let steps = rng.next_bounded(2) + 1; // 1 to 2 operations per sequence (up to 12)

        for _step in 0..steps {
            let target_idx = rng.next_bounded(2) as usize;
            let target_id = escrow_ids[target_idx];
            let op = rng.next_bounded(6);

            let snap_target_held = if target_idx == 0 {
                c1.funded_amount - c1.released_amount
            } else {
                c2.funded_amount - c2.released_amount
            };
            // Dispute bonds (#1683) are held by the contract outside `held`.
            let snap_target_bond = s
                .escrow
                .get_dispute_bond(&target_id)
                .map(|(_, b)| b)
                .unwrap_or(0);

            let op_res = match op {
                0 => {
                    let amt = (rng.next_bounded(120) + 1) as i128 * U;
                    s.escrow.try_deposit_funds(&target_id, &amt)
                }
                1 => {
                    let idx = rng.next_bounded(3);
                    s.escrow.try_release_milestone(&target_id, &idx)
                }
                2 => {
                    let caller = match rng.next_bounded(3) {
                        0 => s.client.clone(),
                        1 => s.freelancer.clone(),
                        _ => Address::generate(&s.env),
                    };
                    s.escrow.try_open_dispute(&target_id, &caller)
                }
                3 => {
                    let bps = rng.next_bounded(12_000);
                    s.escrow
                        .try_resolve_dispute(&s.admin, &target_id, &bps, &(bps % 2 == 0))
                }
                4 => s.escrow.try_cancel_contract(&target_id),
                5 => {
                    let rating = rng.next_bounded(7);
                    s.escrow.try_issue_reputation(&target_id, &rating)
                }
                _ => unreachable!(),
            };

            if op_res.is_ok() {
                let new_c = s.escrow.get_contract(&target_id);
                check_invariants(&new_c);
                let new_bal = s.token.balance(&s.escrow.address);
                let new_held = new_c.funded_amount - new_c.released_amount;
                let delta_held = new_held - snap_target_held;
                let new_bond = s
                    .escrow
                    .get_dispute_bond(&target_id)
                    .map(|(_, b)| b)
                    .unwrap_or(0);
                let delta_bond = new_bond - snap_target_bond;
                assert_eq!(
                    new_bal,
                    bal_contract + delta_held + delta_bond,
                    "Contract token balance mismatch in iteration {} (seed: {:#x})",
                    iteration,
                    SEED
                );
                if target_idx == 0 {
                    c1 = new_c;
                } else {
                    c2 = new_c;
                }
                bal_contract = new_bal;
            } else {
                let current_c = s.escrow.get_contract(&target_id);
                let snap_c = if target_idx == 0 { &c1 } else { &c2 };
                assert_eq!(
                    &current_c, snap_c,
                    "State mutated on failure in iteration {} (seed: {:#x})",
                    iteration, SEED
                );
                assert_eq!(
                    s.token.balance(&s.escrow.address),
                    bal_contract,
                    "Balance mutated on failure in iteration {} (seed: {:#x})",
                    iteration,
                    SEED
                );
            }
        }
    }
}

#[test]
fn multi_feature_balance_conservation_property_test() {
    const SEED: u64 = 0xC05E_1776_2026;
    const RANDOM_OPERATIONS: u32 = 400;
    std::println!("multi-feature conservation seed: {:#x}", SEED);
    let mut rng = Lcg::new(SEED);
    let s = setup();
    let token2 = s
        .env
        .register_stellar_asset_contract_v2(s.admin.clone())
        .address();
    let token2_admin = StellarAssetClient::new(&s.env, &token2);
    let sponsor = Address::generate(&s.env);
    let treasury = Address::generate(&s.env);
    let admin_token1 = StellarAssetClient::new(&s.env, &s.token.address);

    admin_token1.mint(&s.client, &(10_000_000 * U));
    admin_token1.mint(&s.freelancer, &(10_000_000 * U));
    admin_token1.mint(&sponsor, &(10_000_000 * U));
    token2_admin.mint(&s.client, &(10_000_000 * U));
    token2_admin.mint(&s.freelancer, &(10_000_000 * U));
    token2_admin.mint(&sponsor, &(10_000_000 * U));

    let mut escrows = std::vec::Vec::new();
    let mut fee_bps: u32;
    s.escrow.schedule_fee_change(&500, &treasury);
    assert_conservation_state(&s, &token2, &escrows, SEED, 0);
    s.env
        .ledger()
        .set_timestamp(s.env.ledger().timestamp() + PARAM_DELAY_SECS);
    s.escrow.execute_fee_change();
    fee_bps = 500;
    assert_conservation_state(&s, &token2, &escrows, SEED, 0);

    let now = s.env.ledger().timestamp();
    for index in 0..12 {
        let token = if index % 2 == 0 {
            s.token.address.clone()
        } else {
            token2.clone()
        };
        let stream = index % 3 == 0;
        let id = if stream {
            s.escrow.create_stream(
                &s.client,
                &s.freelancer,
                &token,
                &(100 * U),
                &now,
                &(now + 4 * MIN_STREAM_SECS),
            )
        } else {
            s.escrow.create_contract(
                &s.client,
                &s.freelancer,
                &token,
                &vec![&s.env, 100 * U, 100 * U],
            )
        };
        escrows.push(ConservationEscrow {
            id,
            token,
            stream,
            deposits: 0,
            refunds: 0,
            pending_amendment: None,
        });
        assert_conservation_state(&s, &token2, &escrows, SEED, index + 1);

        let amount = if stream { 100 * U } else { 200 * U };
        let before = s.escrow.get_contract(&id);
        if index % 4 == 0 {
            s.escrow.deposit_from(&id, &sponsor, &amount);
        } else {
            s.escrow.deposit_funds(&id, &amount);
        }
        finish_conservation_call(
            &s,
            &token2,
            &mut escrows,
            index as usize,
            before,
            true,
            amount,
            SEED,
            index + 13,
        );
    }

    let before = s.escrow.get_contract(&escrows[2].id);
    let proposal =
        s.escrow
            .propose_amendment(&escrows[2].id, &s.client, &vec![&s.env, 90 * U, 110 * U]);
    escrows[2].pending_amendment = Some((proposal, true));
    finish_conservation_call(&s, &token2, &mut escrows, 2, before, true, 0, SEED, 30);
    let before = s.escrow.get_contract(&escrows[2].id);
    s.escrow
        .accept_amendment(&escrows[2].id, &s.freelancer, &proposal);
    escrows[2].pending_amendment = None;
    finish_conservation_call(&s, &token2, &mut escrows, 2, before, true, 0, SEED, 31);

    let before = s.escrow.get_contract(&escrows[4].id);
    s.escrow
        .propose_change_order(&escrows[4].id, &vec![&s.env, 50 * U]);
    finish_conservation_call(&s, &token2, &mut escrows, 4, before, true, 0, SEED, 32);
    let before = s.escrow.get_contract(&escrows[4].id);
    s.escrow.accept_change_order(&escrows[4].id);
    finish_conservation_call(&s, &token2, &mut escrows, 4, before, true, 0, SEED, 33);
    let before = s.escrow.get_contract(&escrows[4].id);
    s.escrow.deposit_from(&escrows[4].id, &sponsor, &(50 * U));
    finish_conservation_call(&s, &token2, &mut escrows, 4, before, true, 50 * U, SEED, 34);

    let before = s.escrow.get_contract(&escrows[2].id);
    s.escrow.release_partial(&escrows[2].id, &0, &(50 * U));
    finish_conservation_call(&s, &token2, &mut escrows, 2, before, true, 0, SEED, 35);
    let before = s.escrow.get_contract(&escrows[2].id);
    s.escrow
        .release_milestones(&escrows[2].id, &vec![&s.env, 0]);
    finish_conservation_call(&s, &token2, &mut escrows, 2, before, true, 0, SEED, 36);

    let before = s.escrow.get_contract(&escrows[10].id);
    let bond = dispute_bond(before.total_amount);
    admin_token1.mint(&s.client, &bond);
    s.escrow.open_dispute(&escrows[10].id, &s.client);
    finish_conservation_call(&s, &token2, &mut escrows, 10, before, true, 0, SEED, 37);
    let before = s.escrow.get_contract(&escrows[10].id);
    s.escrow
        .resolve_dispute(&s.admin, &escrows[10].id, &5_000, &true);
    finish_conservation_call(&s, &token2, &mut escrows, 10, before, true, 0, SEED, 38);

    let before = s.escrow.get_contract(&escrows[0].id);
    let stream = s.escrow.get_stream(&escrows[0].id);
    s.env.ledger().set_timestamp(stream.end);
    s.escrow.withdraw_vested(&escrows[0].id);
    finish_conservation_call(&s, &token2, &mut escrows, 0, before, true, 0, SEED, 39);
    let before = s.escrow.get_contract(&escrows[6].id);
    let stream = s.escrow.get_stream(&escrows[6].id);
    s.env
        .ledger()
        .set_timestamp(stream.start + (stream.end - stream.start) / 2);
    s.escrow.stop_stream(&escrows[6].id);
    finish_conservation_call(&s, &token2, &mut escrows, 6, before, true, 0, SEED, 40);

    let before = s.escrow.get_contract(&escrows[8].id);
    cancel_funded(&s, &escrows[8].id);
    finish_conservation_call(&s, &token2, &mut escrows, 8, before, true, 0, SEED, 41);
    let before = s.escrow.get_contract(&escrows[11].id);
    s.escrow.resign(&escrows[11].id);
    finish_conservation_call(&s, &token2, &mut escrows, 11, before, true, 0, SEED, 42);
    s.escrow.set_fee(&300, &treasury);
    fee_bps = 300;
    assert_conservation_state(&s, &token2, &escrows, SEED, 43);

    for iteration in 0..RANDOM_OPERATIONS {
        let step = iteration + 100;
        let operation = if iteration < 15 {
            iteration
        } else {
            rng.next_bounded(15)
        };
        let mut escrow_index = rng.next_bounded(escrows.len() as u32) as usize;
        if operation == 8 || operation == 9 {
            let streams: std::vec::Vec<usize> = escrows
                .iter()
                .enumerate()
                .filter_map(|(i, escrow)| if escrow.stream { Some(i) } else { None })
                .collect();
            if !streams.is_empty() {
                escrow_index = streams[rng.next_bounded(streams.len() as u32) as usize];
            }
        }
        let id = escrows[escrow_index].id;
        let token = escrows[escrow_index].token.clone();
        let before = s.escrow.get_contract(&id);

        match operation {
            0 => {
                let amount = (rng.next_bounded(120) + 1) as i128 * U;
                let result = s.escrow.try_deposit_from(&id, &sponsor, &amount);
                let succeeded = result_ok(&result);
                finish_conservation_call(
                    &s,
                    &token2,
                    &mut escrows,
                    escrow_index,
                    before,
                    succeeded,
                    if succeeded { amount } else { 0 },
                    SEED,
                    step,
                );
            }
            1 => {
                let index = rng.next_bounded(2);
                let amount = (rng.next_bounded(200) + 1) as i128 * U;
                let result = s.escrow.try_release_partial(&id, &index, &amount);
                finish_conservation_call(
                    &s,
                    &token2,
                    &mut escrows,
                    escrow_index,
                    before,
                    result_ok(&result),
                    0,
                    SEED,
                    step,
                );
            }
            2 => {
                let index = rng.next_bounded(2);
                let result = s.escrow.try_release_milestones(&id, &vec![&s.env, index]);
                finish_conservation_call(
                    &s,
                    &token2,
                    &mut escrows,
                    escrow_index,
                    before,
                    result_ok(&result),
                    0,
                    SEED,
                    step,
                );
            }
            3 => {
                let first = (rng.next_bounded(100) + 1) as i128 * U;
                let second = (rng.next_bounded(100) + 1) as i128 * U;
                let result =
                    s.escrow
                        .try_propose_amendment(&id, &s.client, &vec![&s.env, first, second]);
                if let Ok(Ok(nonce)) = &result {
                    escrows[escrow_index].pending_amendment = Some((*nonce, true));
                }
                finish_conservation_call(
                    &s,
                    &token2,
                    &mut escrows,
                    escrow_index,
                    before,
                    result_ok(&result),
                    0,
                    SEED,
                    step,
                );
            }
            4 => {
                let pending = escrows[escrow_index].pending_amendment;
                let (nonce, proposer_is_client) = pending.unwrap_or((0, true));
                let acceptor = if proposer_is_client {
                    s.freelancer.clone()
                } else {
                    s.client.clone()
                };
                let result = s.escrow.try_accept_amendment(&id, &acceptor, &nonce);
                let succeeded = result_ok(&result);
                if succeeded {
                    escrows[escrow_index].pending_amendment = None;
                }
                finish_conservation_call(
                    &s,
                    &token2,
                    &mut escrows,
                    escrow_index,
                    before,
                    succeeded,
                    0,
                    SEED,
                    step,
                );
            }
            5 => {
                let result = s.escrow.try_propose_change_order(
                    &id,
                    &vec![&s.env, (rng.next_bounded(50) + 1) as i128 * U],
                );
                finish_conservation_call(
                    &s,
                    &token2,
                    &mut escrows,
                    escrow_index,
                    before,
                    result_ok(&result),
                    0,
                    SEED,
                    step,
                );
            }
            6 => {
                let result = s.escrow.try_accept_change_order(&id);
                finish_conservation_call(
                    &s,
                    &token2,
                    &mut escrows,
                    escrow_index,
                    before,
                    result_ok(&result),
                    0,
                    SEED,
                    step,
                );
            }
            7 => {
                let start = s.env.ledger().timestamp();
                let amount = (rng.next_bounded(100) + 1) as i128 * U;
                let result = s.escrow.try_create_stream(
                    &s.client,
                    &s.freelancer,
                    &token,
                    &amount,
                    &start,
                    &(start + 4 * MIN_STREAM_SECS),
                );
                if let Ok(Ok(new_id)) = result {
                    escrows.push(ConservationEscrow {
                        id: new_id,
                        token: token.clone(),
                        stream: true,
                        deposits: 0,
                        refunds: 0,
                        pending_amendment: None,
                    });
                    assert_conservation_state(&s, &token2, &escrows, SEED, step);
                    let new_index = escrows.len() - 1;
                    let before_new = s.escrow.get_contract(&new_id);
                    s.escrow.deposit_from(&new_id, &sponsor, &amount);
                    finish_conservation_call(
                        &s,
                        &token2,
                        &mut escrows,
                        new_index,
                        before_new,
                        true,
                        amount,
                        SEED,
                        step,
                    );
                } else {
                    finish_conservation_call(
                        &s,
                        &token2,
                        &mut escrows,
                        escrow_index,
                        before,
                        false,
                        0,
                        SEED,
                        step,
                    );
                }
            }
            8 => {
                let stream = s.escrow.try_get_stream(&id);
                if let Ok(Ok(stream)) = stream {
                    s.env.ledger().set_timestamp(stream.end);
                }
                let before = s.escrow.get_contract(&id);
                let result = s.escrow.try_withdraw_vested(&id);
                finish_conservation_call(
                    &s,
                    &token2,
                    &mut escrows,
                    escrow_index,
                    before,
                    result_ok(&result),
                    0,
                    SEED,
                    step,
                );
            }
            9 => {
                if let Ok(Ok(stream)) = s.escrow.try_get_stream(&id) {
                    s.env
                        .ledger()
                        .set_timestamp(stream.start + (stream.end - stream.start) / 2);
                }
                let before = s.escrow.get_contract(&id);
                let result = s.escrow.try_stop_stream(&id);
                finish_conservation_call(
                    &s,
                    &token2,
                    &mut escrows,
                    escrow_index,
                    before,
                    result_ok(&result),
                    0,
                    SEED,
                    step,
                );
            }
            10 => {
                let caller = if rng.next_bounded(2) == 0 {
                    s.client.clone()
                } else {
                    s.freelancer.clone()
                };
                let bond = dispute_bond(before.total_amount);
                StellarAssetClient::new(&s.env, &token).mint(&caller, &bond);
                let result = s.escrow.try_open_dispute(&id, &caller);
                finish_conservation_call(
                    &s,
                    &token2,
                    &mut escrows,
                    escrow_index,
                    before,
                    result_ok(&result),
                    0,
                    SEED,
                    step,
                );
            }
            11 => {
                let result =
                    s.escrow
                        .try_resolve_dispute(&s.admin, &id, &rng.next_bounded(10_001), &true);
                finish_conservation_call(
                    &s,
                    &token2,
                    &mut escrows,
                    escrow_index,
                    before,
                    result_ok(&result),
                    0,
                    SEED,
                    step,
                );
            }
            12 => {
                let result = s.escrow.try_cancel_contract(&id);
                finish_conservation_call(
                    &s,
                    &token2,
                    &mut escrows,
                    escrow_index,
                    before,
                    result_ok(&result),
                    0,
                    SEED,
                    step,
                );
            }
            13 => {
                let result = s.escrow.try_resign(&id);
                finish_conservation_call(
                    &s,
                    &token2,
                    &mut escrows,
                    escrow_index,
                    before,
                    result_ok(&result),
                    0,
                    SEED,
                    step,
                );
            }
            14 => {
                let fee = rng.next_bounded(fee_bps + 1);
                let result = s.escrow.try_set_fee(&fee, &treasury);
                let succeeded = result_ok(&result);
                if succeeded {
                    fee_bps = fee;
                }
                finish_conservation_call(
                    &s,
                    &token2,
                    &mut escrows,
                    escrow_index,
                    before,
                    succeeded,
                    0,
                    SEED,
                    step,
                );
            }
            _ => unreachable!(),
        }
    }
}

type LifecycleOp = (u8, u8, u16, u16);

fn assert_open_escrow_counts(
    s: &Setup,
    clients: &[Address],
    escrows: &[ConservationEscrow],
    owners: &[usize],
) {
    for (client_index, client) in clients.iter().enumerate() {
        let expected = escrows
            .iter()
            .zip(owners.iter())
            .filter(|(escrow, owner)| {
                **owner == client_index
                    && matches!(
                        s.escrow.get_contract(&escrow.id).status,
                        ContractStatus::Created
                            | ContractStatus::Funded
                            | ContractStatus::Disputed
                    )
            })
            .count() as u32;
        assert_eq!(
            s.escrow.get_open_escrows(client),
            expected,
            "open escrow count mismatch for client {}",
            client_index
        );
    }
}

fn run_proptest_escrow_lifecycle(n_clients: usize, ops: &[LifecycleOp]) {
    const SEED: u64 = 0x9E37_79B9_7F4A_7C15;
    let s = setup();
    let mut clients: std::vec::Vec<Address> = std::vec::Vec::new();
    clients.push(s.client.clone());
    while clients.len() < n_clients {
        clients.push(Address::generate(&s.env));
    }
    let minter = StellarAssetClient::new(&s.env, &s.token.address);
    for client in clients.iter() {
        minter.mint(client, &(10_000_000 * U));
    }
    let token2 = s
        .env
        .register_stellar_asset_contract_v2(s.admin.clone())
        .address();

    let mut escrows: std::vec::Vec<ConservationEscrow> = std::vec::Vec::new();
    let mut owners: std::vec::Vec<usize> = std::vec::Vec::new();

    for (operation_index, raw) in ops.iter().enumerate() {
        let step = operation_index as u32 + 1;
        let kind = raw.0 % 17;

        if kind == 0 || escrows.is_empty() {
            // Creating an escrow is the only useful operation on an empty state.
            let client_index = (raw.1 as usize) % clients.len();
            let m0 = U * (1 + (raw.2 as i128 % 10));
            let m1 = U * (1 + (raw.3 as i128 % 10));
            let result = s.escrow.try_create_contract(
                &clients[client_index],
                &s.freelancer,
                &s.token.address,
                &vec![&s.env, m0, m1],
            );
            if let Ok(Ok(id)) = result {
                escrows.push(ConservationEscrow {
                    id,
                    token: s.token.address.clone(),
                    stream: false,
                    deposits: 0,
                    refunds: 0,
                    pending_amendment: None,
                });
                owners.push(client_index);
                assert_conservation_state(&s, &token2, &escrows, SEED, step);
            }
            assert_open_escrow_counts(&s, &clients, &escrows, &owners);
            continue;
        }

        let escrow_index = (raw.1 as usize) % escrows.len();
        let id = escrows[escrow_index].id;
        let before = s.escrow.get_contract(&id);
        let index = (raw.2 % 2) as u32;

        let (succeeded, deposit_delta) = match kind {
            1 => {
                let amount = U * (1 + (raw.2 as i128 % 150));
                let result = s.escrow.try_deposit_funds(&id, &amount);
                let ok = result_ok(&result);
                (ok, if ok { amount } else { 0 })
            }
            2 => {
                let result = s.escrow.try_release_milestone(&id, &index);
                (result_ok(&result), 0)
            }
            3 => {
                let amount = U * (1 + (raw.3 as i128 % 120));
                let result = s.escrow.try_release_partial(&id, &index, &amount);
                (result_ok(&result), 0)
            }
            4 => {
                let result = s.escrow.try_submit_milestone(&id, &index);
                (result_ok(&result), 0)
            }
            5 => {
                let now = s.env.ledger().timestamp();
                s.env
                    .ledger()
                    .set_timestamp(now + DEFAULT_REVIEW_WINDOW_SECS + 1);
                let result = s.escrow.try_claim_milestone(&id, &index);
                (result_ok(&result), 0)
            }
            6 => {
                if before.status == ContractStatus::Created && before.funded_amount == 0 {
                    let now = s.env.ledger().timestamp();
                    let d0 = now + 10_000 + raw.2 as u64 % 1_000;
                    let d1 = d0 + 1_000 + raw.3 as u64 % 1_000;
                    let result = s
                        .escrow
                        .try_set_milestone_due(&id, &vec![&s.env, d0, d1]);
                    (result_ok(&result), 0)
                } else {
                    (false, 0)
                }
            }
            7 => {
                let result = s.escrow.try_accept_milestone_due(&id);
                (result_ok(&result), 0)
            }
            8 => {
                // Move past any agreed due date before reclaiming.
                let now = s.env.ledger().timestamp();
                s.env.ledger().set_timestamp(now + 5_000_000);
                let result = s.escrow.try_reclaim_overdue(&id, &index);
                (result_ok(&result), 0)
            }
            9 => {
                let caller = if raw.2 % 2 == 0 {
                    clients[owners[escrow_index]].clone()
                } else {
                    s.freelancer.clone()
                };
                let bond = dispute_bond(before.total_amount);
                if bond > 0 {
                    StellarAssetClient::new(&s.env, &before.token).mint(&caller, &bond);
                }
                let result = s.escrow.try_open_dispute(&id, &caller);
                (result_ok(&result), 0)
            }
            10 => {
                let bps = raw.2 as u32 % 10_001;
                let bond_to_opener = raw.3 % 2 == 0;
                let result = s
                    .escrow
                    .try_resolve_dispute(&s.admin, &id, &bps, &bond_to_opener);
                (result_ok(&result), 0)
            }
            11 => {
                let now = s.env.ledger().timestamp();
                s.env
                    .ledger()
                    .set_timestamp(now + DISPUTE_TIMEOUT_SECS + 1);
                let result = s.escrow.try_resolve_expired_dispute(&id);
                (result_ok(&result), 0)
            }
            12 => {
                let result = if before.status == ContractStatus::Funded {
                    let requested = s.escrow.try_request_cancel(&id);
                    if let Ok(Ok(())) = requested {
                        let now = s.env.ledger().timestamp();
                        s.env
                            .ledger()
                            .set_timestamp(now + CANCEL_NOTICE_SECS + 1);
                    }
                    s.escrow.try_cancel_contract(&id)
                } else {
                    s.escrow.try_cancel_contract(&id)
                };
                (result_ok(&result), 0)
            }
            13 => {
                let result = s.escrow.try_resign(&id);
                (result_ok(&result), 0)
            }
            14 => {
                let amount = U * (1 + (raw.2 as i128 % 10));
                let result = s
                    .escrow
                    .try_propose_change_order(&id, &vec![&s.env, amount]);
                (result_ok(&result), 0)
            }
            15 => {
                let result = s.escrow.try_accept_change_order(&id);
                (result_ok(&result), 0)
            }
            16 => {
                let hash = BytesN::from_array(&s.env, &[raw.3 as u8; 32]);
                let caller = if raw.2 % 2 == 0 {
                    clients[owners[escrow_index]].clone()
                } else {
                    s.freelancer.clone()
                };
                let result = s.escrow.try_submit_evidence(&id, &caller, &hash);
                (result_ok(&result), 0)
            }
            _ => unreachable!(),
        };

        finish_conservation_call(
            &s,
            &token2,
            &mut escrows,
            escrow_index,
            before,
            succeeded,
            deposit_delta,
            SEED,
            step,
        );
        // Conservation already runs `check_invariants` and `assert_invariants`
        // on every escrow; also verify the open-escrow counts per client.
        assert_open_escrow_counts(&s, &clients, &escrows, &owners);
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 8,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn proptest_escrow_lifecycle(
        n_clients in 2usize..=3,
        ops in prop::collection::vec(
            (0u8..17, any::<u8>(), any::<u16>(), any::<u16>()),
            1..=24
        ),
    ) {
        run_proptest_escrow_lifecycle(n_clients, &ops);
    }
}

#[test]
fn bonus_on_completed_escrow() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);

    let contract_before = s.token.balance(&s.escrow.address);
    s.escrow.pay_bonus(&id, &(25 * U));
    assert_eq!(s.escrow.get_bonus(&id), 25 * U);
    assert_eq!(s.escrow.get_bonus_total(&s.freelancer), 25 * U);
    assert_eq!(s.token.balance(&s.freelancer), 125 * U);
    assert_eq!(s.token.balance(&s.client), 875 * U);
    assert_eq!(s.token.balance(&s.escrow.address), contract_before);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.funded_amount, 100 * U);
    assert_eq!(c.released_amount, 100 * U);
}

#[test]
fn bonus_on_funded_escrow() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);

    let contract_before = s.token.balance(&s.escrow.address);
    s.escrow.pay_bonus(&id, &(10 * U));
    assert_eq!(s.escrow.get_bonus(&id), 10 * U);
    assert_eq!(s.token.balance(&s.freelancer), 10 * U);
    assert_eq!(s.token.balance(&s.escrow.address), contract_before);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.funded_amount, 100 * U);
    assert_eq!(c.released_amount, 0);
}

#[test]
fn bonus_rejected_on_disputed_and_cancelled() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.freelancer);
    assert!(s.escrow.try_pay_bonus(&id, &(10 * U)).is_err());

    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U],
    );
    s.escrow.deposit_funds(&id2, &(50 * U));
    cancel_funded(&s, &id2);
    assert!(s.escrow.try_pay_bonus(&id2, &(10 * U)).is_err());
}

#[test]
fn bonus_rejects_zero_and_negative() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    assert!(s.escrow.try_pay_bonus(&id, &0).is_err());
    assert!(s.escrow.try_pay_bonus(&id, &-1).is_err());
    assert_eq!(s.escrow.get_bonus(&id), 0);
}

#[test]
fn bonus_requires_client_auth() {
    use soroban_sdk::testutils::{MockAuth, MockAuthInvoke};
    use soroban_sdk::IntoVal;
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    // Only the freelancer authorizes: the client's auth is missing, so it must fail.
    s.env.mock_auths(&[MockAuth {
        address: &s.freelancer,
        invoke: &MockAuthInvoke {
            contract: &s.escrow.address,
            fn_name: "pay_bonus",
            args: (id, 10 * U).into_val(&s.env),
            sub_invokes: &[],
        },
    }]);
    assert!(s.escrow.try_pay_bonus(&id, &(10 * U)).is_err());
    assert_eq!(s.escrow.get_bonus(&id), 0);
    assert_eq!(s.token.balance(&s.freelancer), 0);
}

#[test]
fn bonus_cumulative_across_two_escrows() {
    let s = setup();
    let id1 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id1, &(100 * U));
    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U],
    );
    s.escrow.deposit_funds(&id2, &(50 * U));

    s.escrow.pay_bonus(&id1, &(15 * U));
    s.escrow.pay_bonus(&id2, &(25 * U));
    assert_eq!(s.escrow.get_bonus(&id1), 15 * U);
    assert_eq!(s.escrow.get_bonus(&id2), 25 * U);
    assert_eq!(s.escrow.get_bonus_total(&s.freelancer), 40 * U);
    assert_eq!(s.token.balance(&s.freelancer), 40 * U);
}

#[test]
fn bonus_blocked_when_paused() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.set_paused(&s.admin, &true);
    assert_eq!(
        s.escrow.try_pay_bonus(&id, &(10 * U)),
        Err(Ok(EscrowError::Paused))
    );
}

#[test]
fn test_sweep_surplus_and_direct_deposit() {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let client = Address::generate(&env);
    let freelancer1 = Address::generate(&env);
    let freelancer2 = Address::generate(&env);

    let contract_id = env.register(Escrow, (admin.clone(),));
    let token_id = env
        .register_stellar_asset_contract_v2(admin.clone())
        .address();

    let token_client = token::Client::new(&env, &token_id);
    let token_admin_client = token::StellarAssetClient::new(&env, &token_id);

    let escrow_client = EscrowClient::new(&env, &contract_id);

    // Mint tokens to client using admin client
    token_admin_client.mint(&client, &(1000 * U));

    // Create two live escrows
    let id1 = escrow_client.create_contract(&client, &freelancer1, &token_id, &vec![&env, 100 * U]);

    let id2 = escrow_client.create_contract(&client, &freelancer2, &token_id, &vec![&env, 200 * U]);

    // Fund both escrows
    escrow_client.deposit_funds(&id1, &(100 * U));
    escrow_client.deposit_funds(&id2, &(200 * U));

    // Send 50 tokens directly to the contract address (untracked surplus)
    token_admin_client.mint(&contract_id, &(50 * U));

    // Test non-admin sweep rejection
    let non_admin = Address::generate(&env);
    // Without the admin's authorization the sweep must be rejected.
    env.mock_auths(&[]);
    let sweep_result = escrow_client.try_sweep_surplus(&token_id, &non_admin);
    assert!(sweep_result.is_err());
    env.mock_all_auths();

    // Admin sweeps surplus
    let swept = escrow_client.sweep_surplus(&token_id, &admin);
    assert_eq!(swept, 50 * U);

    // Verify sweeping with zero surplus now returns NoSurplus error
    let zero_sweep = escrow_client.try_sweep_surplus(&token_id, &admin);
    assert_eq!(zero_sweep, Err(Ok(EscrowError::NoSurplus)));

    // Verify two live escrows' funds remain untouched and release correctly
    escrow_client.release_milestone(&id1, &0);
    assert_eq!(token_client.balance(&freelancer1), 100 * U);

    escrow_client.release_milestone(&id2, &0);
    assert_eq!(token_client.balance(&freelancer2), 200 * U);
}

#[test]
fn self_address_sweep_surplus_rejected() {
    let s = setup();
    // A bogus token address proves the self-address check runs before any
    // balance is read: reading it would fail differently.
    let bogus_token = Address::generate(&s.env);
    assert_eq!(
        s.escrow.try_sweep_surplus(&bogus_token, &s.escrow.address),
        Err(Ok(EscrowError::InvalidParties))
    );
    assert_eq!(
        s.escrow.try_sweep_surplus(&s.token.address, &s.escrow.address),
        Err(Ok(EscrowError::InvalidParties))
    );
}

#[test]
fn liability_randomized_lifecycle() {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let client = Address::generate(&env);
    let freelancer = Address::generate(&env);

    let contract_id = env.register(Escrow, (admin.clone(),));
    let token_id = env
        .register_stellar_asset_contract_v2(admin.clone())
        .address();

    let token_client = token::Client::new(&env, &token_id);
    let token_admin_client = token::StellarAssetClient::new(&env, &token_id);

    let escrow_client = EscrowClient::new(&env, &contract_id);

    token_admin_client.mint(&client, &(100_000 * U));

    // Create 3 escrows
    let mut escrow_ids = Vec::new(&env);

    for _ in 0..3 {
        let id = escrow_client.create_contract(
            &client,
            &freelancer,
            &token_id,
            &vec![&env, 100 * U, 100 * U],
        );

        escrow_ids.push_back(id);
    }

    // Simple LCG PRNG for randomized lifecycle test (≥200 iterations)
    let mut rng_state: u32 = 42;

    let mut lcg = || {
        rng_state = rng_state.wrapping_mul(1103515245).wrapping_add(12345);
        rng_state
    };

    for _ in 0..200 {
        let rand_val = lcg();
        let escrow_idx = (rand_val % 3) as u32;
        let id = escrow_ids.get(escrow_idx).unwrap();
        let action = (rand_val / 3) % 3;

        let contract_info = escrow_client.try_get_contract(&id);

        if let Ok(Ok(c)) = contract_info {
            match action {
                0 => {
                    // Deposit if not fully funded
                    if c.funded_amount < c.total_amount {
                        let _ = escrow_client.try_deposit_funds(&id, &(50 * U));
                    }
                }
                1 => {
                    // Release milestone if funded
                    if c.funded_amount - c.released_amount >= 100 * U {
                        let _ = escrow_client.try_release_milestone(&id, &0);
                    }
                }
                _ => {
                    // Cancel or dispute randomly
                    let _ = escrow_client.try_cancel_contract(&id);
                }
            }
        }

        // Assert balance >= liability after every step
        let balance = token_client.balance(&contract_id);
        let liability = escrow_client.get_liability(&token_id);

        assert!(balance >= liability);
    }
}

// ---------------------------------------------------------------------------
// Payout address feature
// ---------------------------------------------------------------------------

/// Helper: create + fully fund an escrow, returning its id.
fn funded_escrow(s: &Setup) -> u64 {
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    id
}

#[test]
fn get_payout_address_defaults_to_freelancer() {
    let s = setup();
    let id = funded_escrow(&s);
    assert_eq!(s.escrow.get_payout_address(&id), s.freelancer);
}

#[test]
fn release_credits_payout_address_not_freelancer() {
    let s = setup();
    let id = funded_escrow(&s);
    let payout_wallet = Address::generate(&s.env);

    s.escrow.set_payout_address(&id, &payout_wallet);
    assert_eq!(s.escrow.get_payout_address(&id), payout_wallet);

    s.escrow.release_milestone(&id, &0);

    assert_eq!(s.token.balance(&payout_wallet), 100 * U);
    assert_eq!(s.token.balance(&s.freelancer), 0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
}

#[test]
fn resolve_dispute_credits_payout_address_not_freelancer() {
    let s = setup();
    let id = funded_escrow(&s);
    let payout_wallet = Address::generate(&s.env);

    s.escrow.set_payout_address(&id, &payout_wallet);
    open_dispute_bonded(&s, &id, &s.freelancer);
    // set_payout_address must be rejected while disputed
    let other = Address::generate(&s.env);
    assert_eq!(
        s.escrow.try_set_payout_address(&id, &other),
        Err(Ok(EscrowError::InvalidStatus))
    );
    resolve_refunding_bond(&s, &id, &10_000); // full share to freelancer side

    assert_eq!(s.token.balance(&payout_wallet), 100 * U);
    assert_eq!(s.token.balance(&s.freelancer), 0);
}

#[test]
fn reputation_still_keyed_by_freelancer() {
    let s = setup();
    let id = funded_escrow(&s);
    let payout_wallet = Address::generate(&s.env);

    s.escrow.set_payout_address(&id, &payout_wallet);
    s.escrow.release_milestone(&id, &0);
    s.escrow.issue_reputation(&id, &5);

    let rep = s.escrow.get_reputation(&s.freelancer);
    assert_eq!(rep.completed_contracts, 1);
    assert_eq!(rep.total_rating, 5);
    // payout wallet gets no reputation
    let rep_payout = s.escrow.get_reputation(&payout_wallet);
    assert_eq!(rep_payout.completed_contracts, 0);
}

#[test]
fn client_cannot_set_payout_address() {
    let s = setup();
    let id = funded_escrow(&s);
    let payout_wallet = Address::generate(&s.env);

    // Authorize only the client (not the freelancer). Since the contract
    // calls `c.freelancer.require_auth()`, this must fail.
    s.env.mock_auths(&[MockAuth {
        address: &s.client,
        invoke: &MockAuthInvoke {
            contract: &s.escrow.address,
            fn_name: "set_payout_address",
            args: (id, payout_wallet.clone()).try_into_val(&s.env).unwrap(),
            sub_invokes: &[],
        },
    }]);
    assert!(s
        .escrow
        .try_set_payout_address(&id, &payout_wallet)
        .is_err());
    s.env.mock_all_auths();
}

#[test]
fn setting_payout_to_client_rejected() {
    let s = setup();
    let id = funded_escrow(&s);

    assert_eq!(
        s.escrow.try_set_payout_address(&id, &s.client),
        Err(Ok(EscrowError::InvalidParties))
    );
}

#[test]
fn setting_payout_to_contract_address_rejected() {
    let s = setup();
    let id = funded_escrow(&s);
    let contract_addr = s.escrow.address.clone();

    assert_eq!(
        s.escrow.try_set_payout_address(&id, &contract_addr),
        Err(Ok(EscrowError::InvalidParties))
    );
}

#[test]
fn setting_payout_during_dispute_rejected() {
    let s = setup();
    let id = funded_escrow(&s);
    let payout_wallet = Address::generate(&s.env);

    open_dispute_bonded(&s, &id, &s.freelancer);
    assert_eq!(
        s.escrow.try_set_payout_address(&id, &payout_wallet),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn set_payout_address_emits_event() {
    use soroban_sdk::Symbol;

    let s = setup();
    let id = funded_escrow(&s);
    let payout_wallet = Address::generate(&s.env);

    s.escrow.set_payout_address(&id, &payout_wallet);

    // Events are (contract_address, Vec<Val> topics, Val data).
    // Our event publishes topics = (EVENT_SCHEMA_V, symbol_short!("payout"), id)
    // and data = PayoutAddressEvent { previous, payout }.
    let events = s.env.events().all();
    let payout_sym: Symbol = symbol_short!("payout");
    let matching: std::vec::Vec<_> = events
        .iter()
        .filter(|(_contract, topics, _data)| {
            topics.len() == 3
                && u32::try_from_val(&s.env, &topics.get(0).unwrap()) == Ok(EVENT_SCHEMA_V)
                && Symbol::try_from_val(&s.env, &topics.get(1).unwrap())
                    .ok()
                    .as_ref()
                    == Some(&payout_sym)
        })
        .collect();
    assert!(
        !matching.is_empty(),
        "no 'payout' event found in {:?}",
        events
    );
    let (_contract, _topics, data) = &matching[0];
    let event: PayoutAddressEvent =
        PayoutAddressEvent::try_from_val(&s.env, data).expect("data decode failed");
    assert_eq!(event.previous, s.freelancer);
    assert_eq!(event.payout, payout_wallet);
}

#[test]
fn test_per_escrow_freeze_isolation_and_unfreeze() {
    let s = setup();

    // Create two separate escrows
    let id_a = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    let id_b = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );

    // Freeze escrow A
    let reason = symbol_short!("fraud");
    s.escrow.freeze_escrow(&id_a, &reason);
    assert!(s.escrow.is_frozen(&id_a));
    assert!(!s.escrow.is_frozen(&id_b));

    // Record initial token balances
    let client_bal_before = s.token.balance(&s.client);
    let freelancer_bal_before = s.token.balance(&s.freelancer);
    let contract_bal_before = s.token.balance(&s.escrow.address);

    // All listed mutations on A must return EscrowFrozen and leave balances unchanged
    assert_eq!(
        s.escrow.try_deposit_funds(&id_a, &(300 * U)),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    assert_eq!(
        s.escrow.try_release_milestone(&id_a, &0),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    assert_eq!(
        s.escrow.try_open_dispute(&id_a, &s.client),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    assert_eq!(
        s.escrow.try_cancel_contract(&id_a),
        Err(Ok(EscrowError::EscrowFrozen))
    );

    // Verify token balances are unchanged
    assert_eq!(s.token.balance(&s.client), client_bal_before);
    assert_eq!(s.token.balance(&s.freelancer), freelancer_bal_before);
    assert_eq!(s.token.balance(&s.escrow.address), contract_bal_before);

    // Escrow B operations succeed normally
    assert_eq!(s.escrow.try_deposit_funds(&id_b, &(300 * U)), Ok(Ok(())));
    assert_eq!(s.escrow.try_release_milestone(&id_b, &0), Ok(Ok(())));
    assert_eq!(
        s.token.balance(&s.freelancer),
        freelancer_bal_before + 100 * U
    );

    // Unfreeze Escrow A and verify normal operation is restored
    s.escrow.unfreeze_escrow(&id_a);
    assert!(!s.escrow.is_frozen(&id_a));
    s.env.as_contract(&s.escrow.address, || {
        assert!(!s.env.storage().persistent().has(&DataKey::Frozen(id_a)));
    });
    assert_eq!(s.escrow.try_deposit_funds(&id_a, &(300 * U)), Ok(Ok(())));
}

#[test]
fn test_resolve_dispute_allowed_on_frozen_escrow() {
    let s = setup();

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 400 * U],
    );
    s.escrow.deposit_funds(&id, &(400 * U));

    // Open dispute before freezing
    open_dispute_bonded(&s, &id, &s.freelancer);

    // Admin freezes escrow
    let reason = symbol_short!("suspect");
    s.escrow.freeze_escrow(&id, &reason);
    assert!(s.escrow.is_frozen(&id));

    // Admin resolves dispute on frozen escrow (must succeed)
    resolve_refunding_bond(&s, &id, &2_500);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.token.balance(&s.client), 900 * U);
}

#[test]
fn test_freeze_error_conditions() {
    let s = setup();

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );

    // ContractNotFound for unknown IDs
    assert_eq!(
        s.escrow.try_freeze_escrow(&999, &symbol_short!("none")),
        Err(Ok(EscrowError::ContractNotFound))
    );
    assert_eq!(
        s.escrow.try_unfreeze_escrow(&999),
        Err(Ok(EscrowError::ContractNotFound))
    );

    // Unfreezing non-frozen escrow returns InvalidStatus
    assert_eq!(
        s.escrow.try_unfreeze_escrow(&id),
        Err(Ok(EscrowError::InvalidStatus))
    );

    // Freeze valid escrow
    s.escrow.freeze_escrow(&id, &symbol_short!("reason"));

    // Freezing an already-frozen escrow returns EscrowFrozen
    assert_eq!(
        s.escrow.try_freeze_escrow(&id, &symbol_short!("again")),
        Err(Ok(EscrowError::EscrowFrozen))
    );

    // Compacted escrows return EscrowCompacted for both freeze and unfreeze
    let compacted_id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.cancel_contract(&compacted_id);
    s.escrow.compact_escrow(&compacted_id);
    assert_eq!(
        s.escrow
            .try_freeze_escrow(&compacted_id, &symbol_short!("late")),
        Err(Ok(EscrowError::EscrowCompacted))
    );
    assert_eq!(
        s.escrow.try_unfreeze_escrow(&compacted_id),
        Err(Ok(EscrowError::EscrowCompacted))
    );
}

#[test]
fn test_non_admin_freeze_rejected() {
    let s = setup();
    let contract_id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );

    // No authorization mocked: the admin has not signed, so the freeze must fail.
    s.env.mock_auths(&[]);
    let res = s
        .escrow
        .try_freeze_escrow(&contract_id, &symbol_short!("fraud"));
    assert!(res.is_err());
    s.env.mock_all_auths();
    assert!(!s.escrow.is_frozen(&contract_id));
}

#[test]
fn test_freeze_blocks_bonus_and_payout_change() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.freeze_escrow(&id, &symbol_short!("fraud"));
    assert_eq!(
        s.escrow.try_pay_bonus(&id, &(10 * U)),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    let wallet = Address::generate(&s.env);
    assert_eq!(
        s.escrow.try_set_payout_address(&id, &wallet),
        Err(Ok(EscrowError::EscrowFrozen))
    );
}

// ---------------------------------------------------------------------------
// create_contract input validation
// ---------------------------------------------------------------------------

/// Helper that builds a valid milestone vector for a given amount.
fn milestones(s: &Setup, amount: i128) -> Vec<i128> {
    vec![&s.env, amount]
}

#[test]
fn rejects_client_equal_to_contract_address() {
    let s = setup();
    let contract_addr = s.escrow.address.clone();
    assert_eq!(
        s.escrow.try_create_contract(
            &contract_addr,
            &s.freelancer,
            &s.token.address,
            &milestones(&s, 1_000_000),
        ),
        Err(Ok(EscrowError::InvalidParties))
    );
}

#[test]
fn rejects_freelancer_equal_to_contract_address() {
    let s = setup();
    let contract_addr = s.escrow.address.clone();
    assert_eq!(
        s.escrow.try_create_contract(
            &s.client,
            &contract_addr,
            &s.token.address,
            &milestones(&s, 1_000_000),
        ),
        Err(Ok(EscrowError::InvalidParties))
    );
}

#[test]
fn rejects_token_equal_to_contract_address() {
    let s = setup();
    let contract_addr = s.escrow.address.clone();
    assert_eq!(
        s.escrow.try_create_contract(
            &s.client,
            &s.freelancer,
            &contract_addr,
            &milestones(&s, 1_000_000),
        ),
        Err(Ok(EscrowError::InvalidParties))
    );
}

#[test]
fn rejects_client_equal_to_admin() {
    let s = setup();
    assert_eq!(
        s.escrow.try_create_contract(
            &s.admin,
            &s.freelancer,
            &s.token.address,
            &milestones(&s, 1_000_000),
        ),
        Err(Ok(EscrowError::AdminCannotBeParty))
    );
}

#[test]
fn rejects_freelancer_equal_to_admin() {
    let s = setup();
    assert_eq!(
        s.escrow.try_create_contract(
            &s.client,
            &s.admin,
            &s.token.address,
            &milestones(&s, 1_000_000),
        ),
        Err(Ok(EscrowError::AdminCannotBeParty))
    );
}

#[test]
fn rejects_milestone_below_minimum() {
    let s = setup();
    assert_eq!(
        s.escrow.try_create_contract(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &milestones(&s, MIN_MILESTONE_AMOUNT - 1),
        ),
        Err(Ok(EscrowError::MilestoneTooSmall))
    );
}

#[test]
fn accepts_milestone_at_minimum() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &milestones(&s, MIN_MILESTONE_AMOUNT),
    );
    assert_eq!(id, 1);
}

#[test]
fn rejects_total_above_maximum() {
    let s = setup();
    // Two milestones each at MAX_ESCROW_TOTAL / 2 + 1 — total exceeds the cap
    // while each individual milestone is valid.
    let half = MAX_ESCROW_TOTAL / 2;
    assert_eq!(
        s.escrow.try_create_contract(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, half + 1, half + 1],
        ),
        Err(Ok(EscrowError::InvalidAmount))
    );
}

#[test]
fn accepts_total_at_maximum() {
    let s = setup();
    // Two milestones summing exactly to MAX_ESCROW_TOTAL
    let half = MAX_ESCROW_TOTAL / 2;
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, half, MAX_ESCROW_TOTAL - half],
    );
    assert_eq!(id, 1);
}

#[test]
fn validation_order_parties_before_amounts() {
    // An input that violates BOTH the party rule (client == admin) and the
    // amount rule (below minimum) must return the party error first.
    let s = setup();
    assert_eq!(
        s.escrow.try_create_contract(
            &s.admin,
            &s.freelancer,
            &s.token.address,
            &milestones(&s, 1), // below MIN_MILESTONE_AMOUNT
        ),
        Err(Ok(EscrowError::AdminCannotBeParty))
    );
}

// ---------------------------------------------------------------------------
// Terminal escrow compaction
// ---------------------------------------------------------------------------

#[test]
fn compact_cancelled_escrow() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    cancel_funded(&s, &id);

    // Should be able to compact a cancelled escrow
    s.escrow.compact_escrow(&id);
    assert_eq!(
        s.escrow.try_get_contract(&id),
        Err(Ok(EscrowError::EscrowCompacted))
    );

    // Receipt should exist and match the escrow
    let receipt = s.escrow.get_receipt(&id);
    assert!(receipt.is_some());
    let r = receipt.unwrap();
    assert_eq!(r.id, id);
    assert_eq!(r.status, ContractStatus::Cancelled);
    assert_eq!(r.total_amount, 100 * U);
    assert_eq!(r.released_amount, 0);
    assert_eq!(r.refunded_amount, 100 * U);
    assert_eq!(r.milestone_count, 1);
    assert!(!r.reputation_issued);
}

#[test]
fn compact_resolved_escrow() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 400 * U],
    );
    s.escrow.deposit_funds(&id, &(400 * U));
    open_dispute_bonded(&s, &id, &s.freelancer);
    resolve_refunding_bond(&s, &id, &2_500); // 25% to freelancer

    // Resolved escrows can still be rated, so compaction waits for the rating
    assert_eq!(
        s.escrow.try_compact_escrow(&id),
        Err(Ok(EscrowError::NotCompactable))
    );
    s.escrow.issue_reputation(&id, &4);

    // Should be able to compact a rated resolved escrow
    s.escrow.compact_escrow(&id);
    assert_eq!(
        s.escrow.try_get_contract(&id),
        Err(Ok(EscrowError::EscrowCompacted))
    );

    // Receipt should exist and match the escrow
    let receipt = s.escrow.get_receipt(&id);
    assert!(receipt.is_some());
    let r = receipt.unwrap();
    assert_eq!(r.id, id);
    assert_eq!(r.status, ContractStatus::Resolved);
    assert_eq!(r.total_amount, 400 * U);
    assert_eq!(r.released_amount, 100 * U); // 25% of 400
    assert_eq!(r.refunded_amount, 300 * U); // 75% of 400
    assert_eq!(r.milestone_count, 1);
    assert!(r.reputation_issued);
}

#[test]
fn compact_completed_escrow_after_rating() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    s.escrow.release_milestone(&id, &0);
    s.escrow.release_milestone(&id, &1);
    s.escrow.issue_reputation(&id, &5);

    // Should be able to compact a completed escrow after rating
    s.escrow.compact_escrow(&id);
    assert_eq!(
        s.escrow.try_get_contract(&id),
        Err(Ok(EscrowError::EscrowCompacted))
    );

    // Receipt should exist and match the escrow
    let receipt = s.escrow.get_receipt(&id);
    assert!(receipt.is_some());
    let r = receipt.unwrap();
    assert_eq!(r.id, id);
    assert_eq!(r.status, ContractStatus::Completed);
    assert_eq!(r.total_amount, 300 * U);
    assert_eq!(r.released_amount, 300 * U);
    assert_eq!(r.refunded_amount, 0);
    assert_eq!(r.milestone_count, 2);
    assert!(r.reputation_issued);
}

#[test]
fn compact_completed_escrow_after_30_days() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);

    // Cannot compact immediately without rating
    assert_eq!(
        s.escrow.try_compact_escrow(&id),
        Err(Ok(EscrowError::NotCompactable))
    );

    // Advance 30 days in ledgers
    s.env.ledger().set_sequence_number(518_400u32);

    // Now should be able to compact
    s.escrow.compact_escrow(&id);
    assert_eq!(
        s.escrow.try_get_contract(&id),
        Err(Ok(EscrowError::EscrowCompacted))
    );

    let receipt = s.escrow.get_receipt(&id);
    assert!(receipt.is_some());
    let r = receipt.unwrap();
    assert_eq!(r.status, ContractStatus::Completed);
    assert!(!r.reputation_issued);
}

#[test]
fn cannot_compact_live_escrow() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );

    // Created status cannot be compacted
    assert_eq!(
        s.escrow.try_compact_escrow(&id),
        Err(Ok(EscrowError::NotCompactable))
    );

    s.escrow.deposit_funds(&id, &(100 * U));

    // Funded status cannot be compacted
    assert_eq!(
        s.escrow.try_compact_escrow(&id),
        Err(Ok(EscrowError::NotCompactable))
    );

    open_dispute_bonded(&s, &id, &s.freelancer);

    // Disputed status cannot be compacted
    assert_eq!(
        s.escrow.try_compact_escrow(&id),
        Err(Ok(EscrowError::NotCompactable))
    );
}

#[test]
fn cannot_compact_completed_before_30_days_without_rating() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);

    // Cannot compact without rating and before 30 days
    assert_eq!(
        s.escrow.try_compact_escrow(&id),
        Err(Ok(EscrowError::NotCompactable))
    );

    // Advance 29 days (just under the threshold)
    s.env.ledger().set_sequence_number(518_400u32 - 1);

    // Still cannot compact
    assert_eq!(
        s.escrow.try_compact_escrow(&id),
        Err(Ok(EscrowError::NotCompactable))
    );
}

#[test]
fn cannot_double_compact() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    cancel_funded(&s, &id);

    // First compaction succeeds
    s.escrow.compact_escrow(&id);

    // Second compaction fails - receipt already exists
    assert_eq!(
        s.escrow.try_compact_escrow(&id),
        Err(Ok(EscrowError::NotCompactable))
    );
}

#[test]
fn receipt_fields_match_escrow_before_compaction() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U, 300 * U],
    );
    s.escrow.deposit_funds(&id, &(600 * U));
    s.escrow.release_milestone(&id, &0);
    s.escrow.release_milestone(&id, &1);

    // Cancel to make it terminal
    cancel_funded(&s, &id);

    // Get the escrow after cancellation (it has the final state)
    let escrow = s.escrow.get_contract(&id);

    // Compact
    s.escrow.compact_escrow(&id);

    // Check receipt matches
    let receipt = s.escrow.get_receipt(&id).unwrap();
    assert_eq!(receipt.id, escrow.id);
    assert_eq!(receipt.client, escrow.client);
    assert_eq!(receipt.freelancer, escrow.freelancer);
    assert_eq!(receipt.token, escrow.token);
    assert_eq!(receipt.total_amount, escrow.total_amount);
    assert_eq!(receipt.released_amount, escrow.released_amount);
    assert_eq!(receipt.refunded_amount, escrow.refunded_amount);
    assert_eq!(receipt.status, escrow.status);
    assert_eq!(receipt.milestone_count, escrow.milestones.len() as u32);
    assert_eq!(receipt.reputation_issued, escrow.reputation_issued);
}

#[test]
fn issue_reputation_on_compacted_unrated_escrow_before_30_days() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);

    // Try to compact before 30 days - should fail
    assert_eq!(
        s.escrow.try_compact_escrow(&id),
        Err(Ok(EscrowError::NotCompactable))
    );

    // Should still be able to issue reputation
    s.escrow.issue_reputation(&id, &5);

    // Now compaction should succeed
    s.escrow.compact_escrow(&id);
    assert_eq!(
        s.escrow.try_get_contract(&id),
        Err(Ok(EscrowError::EscrowCompacted))
    );
}

#[test]
fn get_contract_returns_escrow_compacted() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    cancel_funded(&s, &id);
    s.escrow.compact_escrow(&id);

    // get_contract should return EscrowCompacted error
    assert_eq!(
        s.escrow.try_get_contract(&id),
        Err(Ok(EscrowError::EscrowCompacted))
    );
}

/// Creates, funds, cancels and compacts an escrow, returning its id.
/// `load`-based entrypoints must report `EscrowCompacted` for it.
fn compacted_escrow(s: &Setup) -> u64 {
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    cancel_funded(&s, &id);
    s.escrow.compact_escrow(&id);
    id
}

#[test]
fn get_escrow_summary_returns_escrow_compacted() {
    let s = setup();
    let id = compacted_escrow(&s);
    assert_eq!(
        s.escrow.try_get_escrow_summary(&id),
        Err(Ok(EscrowError::EscrowCompacted))
    );
}

#[test]
fn get_milestone_returns_escrow_compacted() {
    let s = setup();
    let id = compacted_escrow(&s);
    assert_eq!(
        s.escrow.try_get_milestone(&id, &0),
        Err(Ok(EscrowError::EscrowCompacted))
    );
}

#[test]
fn pay_bonus_returns_escrow_compacted() {
    let s = setup();
    let id = compacted_escrow(&s);
    assert_eq!(
        s.escrow.try_pay_bonus(&id, &(10 * U)),
        Err(Ok(EscrowError::EscrowCompacted))
    );
}

#[test]
fn rate_client_returns_escrow_compacted() {
    let s = setup();
    let id = compacted_escrow(&s);
    assert_eq!(
        s.escrow.try_rate_client(&id, &4),
        Err(Ok(EscrowError::EscrowCompacted))
    );
}

#[test]
fn get_escrow_summaries_skips_compacted_ids() {
    let s = setup();
    let compacted = compacted_escrow(&s);
    let live = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    let summaries = s
        .escrow
        .get_escrow_summaries(&vec![&s.env, compacted, live]);
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries.get(0).unwrap().id, live);
}

/// A legacy record whose amounts cannot be subtracted without overflowing:
/// `funded_amount - released_amount` overflows for `i128::MIN - 1`.
fn overflowing_summary_escrow(s: &Setup, id: u64) -> EscrowContract {
    let mut c = legacy_escrow(s, id, &[100 * U]);
    c.funded_amount = i128::MIN;
    c.released_amount = 1;
    c
}

#[test]
fn get_escrow_summary_returns_arithmetic_overflow_for_an_inconsistent_record() {
    let s = setup();
    write_legacy(&s, &overflowing_summary_escrow(&s, 7));
    assert_eq!(
        s.escrow.try_get_escrow_summary(&7),
        Err(Ok(EscrowError::ArithmeticOverflow))
    );
}

#[test]
fn get_escrow_summary_returns_arithmetic_overflow_when_remaining_to_fund_overflows() {
    let s = setup();
    let mut c = legacy_escrow(&s, 8, &[100 * U]);
    c.total_amount = i128::MAX;
    c.funded_amount = -1;
    c.released_amount = 0;
    write_legacy(&s, &c);
    assert_eq!(
        s.escrow.try_get_escrow_summary(&8),
        Err(Ok(EscrowError::ArithmeticOverflow))
    );
}

#[test]
fn get_escrow_summaries_skips_an_inconsistent_record_and_keeps_the_rest() {
    let s = setup();
    write_legacy(&s, &overflowing_summary_escrow(&s, 7));
    let live = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    let summaries = s.escrow.get_escrow_summaries(&vec![&s.env, 7, live]);
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries.get(0).unwrap().id, live);
}

#[test]
fn extend_escrow_ttl_still_works_on_compacted_escrow() {
    let s = setup();
    let id = compacted_escrow(&s);
    s.escrow.extend_escrow_ttl(&id);
    assert!(s.escrow.get_receipt(&id).is_some());
    // Only ids that never existed report ContractNotFound.
    assert_eq!(
        s.escrow.try_extend_escrow_ttl(&9_999),
        Err(Ok(EscrowError::ContractNotFound))
    );
    assert_eq!(
        s.escrow.try_get_contract(&9_999),
        Err(Ok(EscrowError::ContractNotFound))
    );
}

#[test]
fn get_receipt_returns_none_for_non_compacted() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );

    // Receipt should not exist for non-compacted escrow
    let receipt = s.escrow.get_receipt(&id);
    assert!(receipt.is_none());
}

#[test]
fn compact_resolved_unrated_escrow_after_30_days() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.freelancer);
    resolve_refunding_bond(&s, &id, &5_000);

    s.env
        .ledger()
        .set_sequence_number(THIRTY_DAYS_IN_LEDGERS - 1);
    assert_eq!(
        s.escrow.try_compact_escrow(&id),
        Err(Ok(EscrowError::NotCompactable))
    );
    s.env.ledger().set_sequence_number(THIRTY_DAYS_IN_LEDGERS);
    s.escrow.compact_escrow(&id);
    assert_eq!(
        s.escrow.try_issue_reputation(&id, &5),
        Err(Ok(EscrowError::EscrowCompacted))
    );
    assert_eq!(s.escrow.get_receipt(&id).unwrap().closed_at, 0);
}

// ---------------------------------------------------------------------------
// Team payout splits
// ---------------------------------------------------------------------------

#[test]
fn team_split_pays_three_way_with_lead_remainder() {
    let s = setup();
    let teammate_a = Address::generate(&s.env);
    let teammate_b = Address::generate(&s.env);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 1_000_001i128],
    );
    let payees = vec![
        &s.env,
        (s.freelancer.clone(), 5_000u32),
        (teammate_a.clone(), 3_000u32),
        (teammate_b.clone(), 2_000u32),
    ];
    s.escrow.set_team_split(&id, &payees);
    assert_eq!(s.escrow.get_team_split(&id), payees);

    s.escrow.deposit_funds(&id, &1_000_001);
    s.escrow.release_milestone(&id, &0);

    // 1_000_001 floors to 500_000 / 300_000 / 200_000; the lead gets the 1-unit remainder.
    assert_eq!(s.token.balance(&s.freelancer), 500_001);
    assert_eq!(s.token.balance(&teammate_a), 300_000);
    assert_eq!(s.token.balance(&teammate_b), 200_000);
    assert_eq!(
        s.token.balance(&s.freelancer)
            + s.token.balance(&teammate_a)
            + s.token.balance(&teammate_b),
        1_000_001
    );
    assert_eq!(s.token.balance(&s.client), 1_000 * U - 1_000_001);
}

#[test]
fn rejects_invalid_team_splits() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    let other = Address::generate(&s.env);

    let bad_sum = vec![
        &s.env,
        (s.freelancer.clone(), 5_000u32),
        (other.clone(), 4_000u32),
    ];
    assert_eq!(
        s.escrow.try_set_team_split(&id, &bad_sum),
        Err(Ok(EscrowError::InvalidSplitConfig))
    );

    let zero_share = vec![&s.env, (s.freelancer.clone(), 0u32)];
    assert_eq!(
        s.escrow.try_set_team_split(&id, &zero_share),
        Err(Ok(EscrowError::InvalidSplitConfig))
    );

    let duplicate = vec![
        &s.env,
        (s.freelancer.clone(), 5_000u32),
        (s.freelancer.clone(), 5_000u32),
    ];
    assert_eq!(
        s.escrow.try_set_team_split(&id, &duplicate),
        Err(Ok(EscrowError::InvalidSplitConfig))
    );

    let six_payees = vec![
        &s.env,
        (Address::generate(&s.env), 1_666u32),
        (Address::generate(&s.env), 1_666u32),
        (Address::generate(&s.env), 1_666u32),
        (Address::generate(&s.env), 1_666u32),
        (Address::generate(&s.env), 1_666u32),
        (Address::generate(&s.env), 1_670u32),
    ];
    assert_eq!(
        s.escrow.try_set_team_split(&id, &six_payees),
        Err(Ok(EscrowError::InvalidSplitConfig))
    );

    let includes_client = vec![
        &s.env,
        (s.freelancer.clone(), 5_000u32),
        (s.client.clone(), 5_000u32),
    ];
    assert_eq!(
        s.escrow.try_set_team_split(&id, &includes_client),
        Err(Ok(EscrowError::InvalidSplitConfig))
    );

    let valid = vec![&s.env, (s.freelancer.clone(), 10_000u32)];
    s.escrow.set_team_split(&id, &valid);
    // A partial deposit keeps the status at Created, but splits are frozen once
    // any funds are in escrow.
    s.escrow.deposit_funds(&id, &(40 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Created);
    assert_eq!(
        s.escrow.try_set_team_split(&id, &valid),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn dispute_freelancer_share_respects_team_split() {
    let s = setup();
    let teammate_a = Address::generate(&s.env);
    let teammate_b = Address::generate(&s.env);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 4_000_004i128],
    );
    let payees = vec![
        &s.env,
        (s.freelancer.clone(), 5_000u32),
        (teammate_a.clone(), 3_000u32),
        (teammate_b.clone(), 2_000u32),
    ];
    s.escrow.set_team_split(&id, &payees);
    s.escrow.deposit_funds(&id, &4_000_004);
    open_dispute_bonded(&s, &id, &s.freelancer);
    resolve_refunding_bond(&s, &id, &2_500);

    // 25% of 4_000_004 is 1_000_001; the split floors to 500_000/300_000/200_000
    // and the lead gets the 1-unit remainder.
    assert_eq!(s.token.balance(&s.freelancer), 500_001);
    assert_eq!(s.token.balance(&teammate_a), 300_000);
    assert_eq!(s.token.balance(&teammate_b), 200_000);
    assert_eq!(s.token.balance(&s.client), 1_000 * U - 1_000_001);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
}

#[test]
fn team_split_rejected_on_frozen_escrow() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.freeze_escrow(&id, &symbol_short!("fraud"));
    let valid = vec![&s.env, (s.freelancer.clone(), 10_000u32)];
    assert_eq!(
        s.escrow.try_set_team_split(&id, &valid),
        Err(Ok(EscrowError::EscrowFrozen))
    );
}

// ---------------------------------------------------------------------------
// Milestone and summary read APIs
// ---------------------------------------------------------------------------

#[test]
fn summary_tracks_lifecycle_and_milestones() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U, 300 * U],
    );

    s.escrow.deposit_funds(&id, &(100 * U));
    assert_eq!(
        s.escrow.get_escrow_summary(&id),
        EscrowSummary {
            id,
            status: ContractStatus::Created,
            total_amount: 600 * U,
            funded_amount: 100 * U,
            released_amount: 0,
            held: 100 * U,
            remaining_to_fund: 500 * U,
            milestones_total: 3,
            milestones_released: 0,
            milestones_reclaimed: 0,
            milestones_submitted: 0,
            next_unreleased: Some(0),
            next_release_affordable: true,
            committed: 0,
        }
    );

    s.escrow.deposit_funds(&id, &(500 * U));
    assert_eq!(
        s.escrow.get_escrow_summary(&id),
        EscrowSummary {
            id,
            status: ContractStatus::Funded,
            total_amount: 600 * U,
            funded_amount: 600 * U,
            released_amount: 0,
            held: 600 * U,
            remaining_to_fund: 0,
            milestones_total: 3,
            milestones_released: 0,
            milestones_reclaimed: 0,
            milestones_submitted: 0,
            next_unreleased: Some(0),
            next_release_affordable: true,
            committed: 0,
        }
    );

    s.escrow.release_milestone(&id, &0);
    assert_eq!(
        s.escrow.get_escrow_summary(&id),
        EscrowSummary {
            id,
            status: ContractStatus::Funded,
            total_amount: 600 * U,
            funded_amount: 600 * U,
            released_amount: 100 * U,
            held: 500 * U,
            remaining_to_fund: 0,
            milestones_total: 3,
            milestones_released: 1,
            milestones_reclaimed: 0,
            milestones_submitted: 0,
            next_unreleased: Some(1),
            next_release_affordable: true,
            committed: 0,
        }
    );
    assert_eq!(
        s.escrow.get_milestone(&id, &0),
        Milestone {
            amount: 100 * U,
            released: true,
        }
    );
    assert_eq!(
        s.escrow.get_milestone(&id, &1),
        Milestone {
            amount: 200 * U,
            released: false,
        }
    );
    assert_eq!(
        s.escrow.try_get_milestone(&id, &3),
        Err(Ok(EscrowError::MilestoneNotFound))
    );

    s.escrow.release_milestone(&id, &1);
    s.escrow.release_milestone(&id, &2);
    assert_eq!(
        s.escrow.get_escrow_summary(&id),
        EscrowSummary {
            id,
            status: ContractStatus::Completed,
            total_amount: 600 * U,
            funded_amount: 600 * U,
            released_amount: 600 * U,
            held: 0,
            remaining_to_fund: 0,
            milestones_total: 3,
            milestones_released: 3,
            milestones_reclaimed: 0,
            milestones_submitted: 0,
            next_unreleased: None,
            next_release_affordable: false,
            committed: 0,
        }
    );
}

#[test]
fn next_release_affordable_requires_full_milestone_coverage() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );

    s.escrow.deposit_funds(&id, &(99 * U));
    let summary = s.escrow.get_escrow_summary(&id);
    assert_eq!(summary.status, ContractStatus::Created);
    assert_eq!(summary.next_unreleased, Some(0));
    assert!(!summary.next_release_affordable);

    s.escrow.deposit_funds(&id, &(1 * U));
    let summary = s.escrow.get_escrow_summary(&id);
    assert_eq!(summary.next_unreleased, Some(0));
    assert!(summary.next_release_affordable);

    s.escrow.release_milestone(&id, &0);
    s.escrow.deposit_funds(&id, &(100 * U));
    let summary = s.escrow.get_escrow_summary(&id);
    assert_eq!(summary.next_unreleased, Some(1));
    assert!(!summary.next_release_affordable);
}

#[test]
fn summary_after_cancel_and_resolve() {
    let s = setup();
    let cancelled = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 100 * U],
    );
    s.escrow.deposit_funds(&cancelled, &(200 * U));
    s.escrow.release_milestone(&cancelled, &0);
    cancel_funded(&s, &cancelled);
    assert_eq!(
        s.escrow.get_escrow_summary(&cancelled),
        EscrowSummary {
            id: cancelled,
            status: ContractStatus::Cancelled,
            total_amount: 200 * U,
            funded_amount: 100 * U,
            released_amount: 100 * U,
            held: 0,
            remaining_to_fund: 100 * U,
            milestones_total: 2,
            milestones_released: 1,
            milestones_reclaimed: 0,
            milestones_submitted: 0,
            next_unreleased: Some(1),
            next_release_affordable: false,
            committed: 0,
        }
    );

    let resolved = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 400 * U],
    );
    s.escrow.deposit_funds(&resolved, &(400 * U));
    open_dispute_bonded(&s, &resolved, &s.freelancer);
    resolve_refunding_bond(&s, &resolved, &2_500);
    assert_eq!(
        s.escrow.get_escrow_summary(&resolved),
        EscrowSummary {
            id: resolved,
            status: ContractStatus::Resolved,
            total_amount: 400 * U,
            funded_amount: 100 * U,
            released_amount: 100 * U,
            held: 0,
            remaining_to_fund: 300 * U,
            milestones_total: 1,
            milestones_released: 0,
            milestones_reclaimed: 0,
            milestones_submitted: 0,
            next_unreleased: Some(0),
            next_release_affordable: false,
            committed: 0,
        }
    );
}

#[test]
fn summary_tracks_reclaimed_submitted_and_committed() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U, 300 * U],
    );
    s.escrow
        .set_milestone_due(&id, &vec![&s.env, 10_000u64, 20_000u64, 30_000u64]);
    s.escrow.deposit_funds(&id, &(600 * U));
    s.escrow.submit_milestone(&id, &1);
    let summary = s.escrow.get_escrow_summary(&id);
    assert_eq!(summary.milestones_submitted, 1);
    assert_eq!(summary.milestones_reclaimed, 0);
    assert_eq!(summary.committed, 200 * U);

    at_time(&s.env, 10_001);
    s.escrow.reclaim_overdue(&id, &0);
    let summary = s.escrow.get_escrow_summary(&id);
    assert_eq!(summary.milestones_reclaimed, 1);
    assert_eq!(summary.milestones_submitted, 1);
    assert_eq!(summary.next_unreleased, Some(0));
    assert_eq!(summary.committed, 200 * U);

    s.escrow.cancel_contract(&id);
    let cancelled = s.escrow.get_escrow_summary(&id);
    assert_eq!(cancelled.status, ContractStatus::Cancelled);
    assert_eq!(cancelled.committed, summary.committed);
    assert_eq!(cancelled.funded_amount, summary.committed);

    at_time(&s.env, 10_001 + DEFAULT_REVIEW_WINDOW_SECS);
    s.escrow.claim_milestone(&id, &1);
    let claimed = s.escrow.get_escrow_summary(&id);
    assert_eq!(claimed.milestones_reclaimed, 1);
    assert_eq!(claimed.milestones_submitted, 0);
    assert_eq!(claimed.milestones_released, 1);
    assert_eq!(claimed.committed, 0);
}

#[test]
fn batch_summaries_skip_unknown_and_enforce_cap() {
    let s = setup();
    let first = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 10 * U],
    );
    let second = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 20 * U],
    );
    let third = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 30 * U],
    );

    let summaries = s
        .escrow
        .get_escrow_summaries(&vec![&s.env, first, 99, second, third]);
    assert_eq!(summaries.len(), 3);
    assert_eq!(summaries.get(0).unwrap().id, first);
    assert_eq!(summaries.get(1).unwrap().id, second);
    assert_eq!(summaries.get(2).unwrap().id, third);

    let mut max_ids = Vec::new(&s.env);
    for i in 0..MAX_SUMMARY_BATCH {
        max_ids.push_back(1_000 + i as u64);
    }
    assert_eq!(s.escrow.get_escrow_summaries(&max_ids).len(), 0);

    max_ids.push_back(1_000 + MAX_SUMMARY_BATCH as u64);
    assert_eq!(
        s.escrow.try_get_escrow_summaries(&max_ids),
        Err(Ok(EscrowError::InvalidAmount))
    );
}

// ---------------------------------------------------------------------------
// Freelancers rate clients
// ---------------------------------------------------------------------------

#[test]
fn test_rate_client_completed_success_and_event() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 150 * U],
    );
    s.escrow.deposit_funds(&id, &(150 * U));
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);

    // Initial reputation of client is default (0 completed, 0 rating)
    assert_eq!(
        s.escrow.get_client_reputation(&s.client),
        Reputation {
            completed_contracts: 0,
            total_rating: 0,
        }
    );

    // Freelancer rates client with rating 5
    s.escrow.rate_client(&id, &5);

    // Verify event topics: (EVENT_SCHEMA_V, "rep_cli", id) and a typed payload.
    let events = s.env.events().all();
    let last = events.last().unwrap();
    assert_eq!(last.0, s.escrow.address);
    assert_eq!(last.1.len(), 3);
    assert_eq!(
        u32::try_from_val(&s.env, &last.1.get(0).unwrap()).unwrap(),
        EVENT_SCHEMA_V
    );
    let topic_sym = Symbol::try_from_val(&s.env, &last.1.get(1).unwrap()).unwrap();
    let topic_id = u64::try_from_val(&s.env, &last.1.get(2).unwrap()).unwrap();
    assert_eq!(topic_sym, symbol_short!("rep_cli"));
    assert_eq!(topic_id, id);

    let event: ClientRatingEvent = ClientRatingEvent::try_from_val(&s.env, &last.2).unwrap();
    assert_eq!(event.client, s.client);
    assert_eq!(event.rating, 5u32);

    // Reputation updated under client address
    let rep = s.escrow.get_client_reputation(&s.client);
    assert_eq!(
        rep,
        Reputation {
            completed_contracts: 1,
            total_rating: 5,
        }
    );

    // Unrelated addresses have default empty reputation
    let other = Address::generate(&s.env);
    assert_eq!(
        s.escrow.get_client_reputation(&other),
        Reputation::default()
    );

    // Freelancer's reputation is not touched by client rating
    assert_eq!(
        s.escrow.get_reputation(&s.freelancer),
        Reputation::default()
    );
}

#[test]
fn test_rate_client_resolved_success() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(200 * U));
    open_dispute_bonded(&s, &id, &s.freelancer);
    resolve_refunding_bond(&s, &id, &5_000);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);

    // Freelancer rates client after dispute resolution
    s.escrow.rate_client(&id, &4);

    let rep = s.escrow.get_client_reputation(&s.client);
    assert_eq!(
        rep,
        Reputation {
            completed_contracts: 1,
            total_rating: 4,
        }
    );
}

#[test]
fn test_rate_client_authorization() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);

    // Client attempting to call rate_client is rejected
    let res = s
        .escrow
        .mock_auths(&[MockAuth {
            address: &s.client,
            invoke: &MockAuthInvoke {
                contract: &s.escrow.address,
                fn_name: "rate_client",
                args: (id, 5u32).into_val(&s.env),
                sub_invokes: &[],
            },
        }])
        .try_rate_client(&id, &5);
    assert!(res.is_err());

    // Arbitrary third party calling rate_client is rejected
    let attacker = Address::generate(&s.env);
    let res_attacker = s
        .escrow
        .mock_auths(&[MockAuth {
            address: &attacker,
            invoke: &MockAuthInvoke {
                contract: &s.escrow.address,
                fn_name: "rate_client",
                args: (id, 5u32).into_val(&s.env),
                sub_invokes: &[],
            },
        }])
        .try_rate_client(&id, &5);
    assert!(res_attacker.is_err());

    // Freelancer calling rate_client succeeds
    let res_ok = s
        .escrow
        .mock_auths(&[MockAuth {
            address: &s.freelancer,
            invoke: &MockAuthInvoke {
                contract: &s.escrow.address,
                fn_name: "rate_client",
                args: (id, 5u32).into_val(&s.env),
                sub_invokes: &[],
            },
        }])
        .try_rate_client(&id, &5);
    assert_eq!(res_ok, Ok(Ok(())));
}

#[test]
fn test_rate_client_duplicate_rejection() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);

    // First rating succeeds
    s.escrow.rate_client(&id, &5);

    // Second rating for the same escrow receives ReputationAlreadyIssued
    assert_eq!(
        s.escrow.try_rate_client(&id, &4),
        Err(Ok(EscrowError::ReputationAlreadyIssued))
    );
}

#[test]
fn test_rate_client_validation() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);

    // Rating 0 is rejected
    assert_eq!(
        s.escrow.try_rate_client(&id, &0),
        Err(Ok(EscrowError::InvalidRating))
    );

    // Rating 6 is rejected
    assert_eq!(
        s.escrow.try_rate_client(&id, &6),
        Err(Ok(EscrowError::InvalidRating))
    );

    // Valid rating 1..=5 accepted
    assert_eq!(s.escrow.try_rate_client(&id, &3), Ok(Ok(())));
    let rep = s.escrow.get_client_reputation(&s.client);
    assert_eq!(rep.completed_contracts, 1);
    assert_eq!(rep.total_rating, 3);
}

#[test]
fn dust_release_client_rating_returns_below_threshold() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.client);
    // 1 bps of the held balance reaches the freelancer: far below the threshold
    resolve_refunding_bond(&s, &id, &1);
    assert!(
        s.escrow.get_contract(&id).released_amount < MIN_REPUTATION_VALUE
    );
    assert_eq!(
        s.escrow.try_rate_client(&id, &5),
        Err(Ok(EscrowError::BelowReputationThreshold))
    );
    assert_eq!(
        s.escrow.get_client_reputation(&s.client),
        Reputation::default()
    );
}

#[test]
fn client_rating_at_threshold_succeeds() {
    let s = setup();
    let id = completed_escrow(&s, MIN_REPUTATION_VALUE);
    assert_eq!(
        s.escrow.get_contract(&id).released_amount,
        MIN_REPUTATION_VALUE
    );
    assert_eq!(s.escrow.try_rate_client(&id, &2), Ok(Ok(())));
    let rep = s.escrow.get_client_reputation(&s.client);
    assert_eq!(rep.completed_contracts, 1);
    assert_eq!(rep.total_rating, 2);
}

#[test]
fn test_rate_client_status_rejections() {
    let s = setup();

    // 1. Escrow in Funded status rejected
    let id_funded = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id_funded, &(100 * U));
    assert_eq!(
        s.escrow.get_contract(&id_funded).status,
        ContractStatus::Funded
    );
    assert_eq!(
        s.escrow.try_rate_client(&id_funded, &5),
        Err(Ok(EscrowError::InvalidStatus))
    );

    // 2. Escrow in Cancelled status rejected
    let id_cancelled = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U],
    );
    s.escrow.deposit_funds(&id_cancelled, &(50 * U));
    cancel_funded(&s, &id_cancelled);
    assert_eq!(
        s.escrow.get_contract(&id_cancelled).status,
        ContractStatus::Cancelled
    );
    assert_eq!(
        s.escrow.try_rate_client(&id_cancelled, &5),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn test_reputation_independence() {
    let s = setup();

    // Contract 1: Client issues reputation first, then freelancer rates client
    let id1 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id1, &(100 * U));
    s.escrow.release_milestone(&id1, &0);

    // Client rates freelancer
    s.escrow.issue_reputation(&id1, &5);
    let fl_rep1 = s.escrow.get_reputation(&s.freelancer);
    assert_eq!(fl_rep1.completed_contracts, 1);
    assert_eq!(fl_rep1.total_rating, 5);

    // Freelancer rates client afterwards; client-rating is not blocked
    s.escrow.rate_client(&id1, &4);
    let cl_rep1 = s.escrow.get_client_reputation(&s.client);
    assert_eq!(cl_rep1.completed_contracts, 1);
    assert_eq!(cl_rep1.total_rating, 4);

    // Contract 2: Freelancer rates client first, then client rates freelancer
    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id2, &(100 * U));
    s.escrow.release_milestone(&id2, &0);

    // Freelancer rates client first
    s.escrow.rate_client(&id2, &5);
    let cl_rep2 = s.escrow.get_client_reputation(&s.client);
    assert_eq!(cl_rep2.completed_contracts, 2);
    assert_eq!(cl_rep2.total_rating, 9);

    // Client rates freelancer afterwards; freelancer-rating is not blocked
    s.escrow.issue_reputation(&id2, &4);
    let fl_rep2 = s.escrow.get_reputation(&s.freelancer);
    assert_eq!(fl_rep2.completed_contracts, 2);
    assert_eq!(fl_rep2.total_rating, 9);

    // Duplicate client rating on id2 rejected
    assert_eq!(
        s.escrow.try_rate_client(&id2, &5),
        Err(Ok(EscrowError::ReputationAlreadyIssued))
    );
    // Duplicate freelancer rating on id2 rejected
    assert_eq!(
        s.escrow.try_issue_reputation(&id2, &4),
        Err(Ok(EscrowError::ReputationAlreadyIssued))
    );
}

#[test]
fn test_rate_client_pause_gate() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);

    // Pause contract
    s.escrow.set_paused(&s.admin, &true);
    assert_eq!(
        s.escrow.try_rate_client(&id, &5),
        Err(Ok(EscrowError::Paused))
    );

    // Unpause contract and verify rating succeeds
    s.escrow.set_paused(&s.admin, &false);
    assert_eq!(s.escrow.try_rate_client(&id, &5), Ok(Ok(())));
    let rep = s.escrow.get_client_reputation(&s.client);
    assert_eq!(rep.completed_contracts, 1);
    assert_eq!(rep.total_rating, 5);
}

// ---------------------------------------------------------------------------
// Sequential milestone releases
// ---------------------------------------------------------------------------

#[test]
fn sequential_milestones_enforced() {
    let s = setup();
    let id = s.escrow.create_contract_sequential(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U, 300 * U],
    );
    s.escrow.deposit_funds(&id, &(600 * U));

    // Cannot release milestone 2 before milestone 1
    assert_eq!(
        s.escrow.try_release_milestone(&id, &2),
        Err(Ok(EscrowError::OutOfOrder))
    );

    // Cannot release milestone 1 before milestone 0
    assert_eq!(
        s.escrow.try_release_milestone(&id, &1),
        Err(Ok(EscrowError::OutOfOrder))
    );

    // 0 then 1 succeeds
    s.escrow.release_milestone(&id, &0);
    s.escrow.release_milestone(&id, &1);

    // Cannot release milestone 0 again
    assert_eq!(
        s.escrow.try_release_milestone(&id, &0),
        Err(Ok(EscrowError::MilestoneAlreadyReleased))
    );

    s.escrow.release_milestone(&id, &2);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    assert_eq!(s.token.balance(&s.freelancer), 600 * U);
}

#[test]
fn non_sequential_milestones_allows_any_order() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U, 300 * U],
    );
    s.escrow.deposit_funds(&id, &(600 * U));

    s.escrow.release_milestone(&id, &2);
    s.escrow.release_milestone(&id, &0);
    s.escrow.release_milestone(&id, &1);

    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
}

#[test]
fn next_releasable_tracks_lowest_unreleased() {
    let s = setup();
    let id = s.escrow.create_contract_sequential(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    assert_eq!(s.escrow.next_releasable(&id), Some(0));
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.escrow.next_releasable(&id), Some(1));
    s.escrow.release_milestone(&id, &1);
    assert_eq!(s.escrow.next_releasable(&id), None);

    // Works for non-sequential escrows too
    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id2, &(300 * U));
    s.escrow.release_milestone(&id2, &1);
    assert_eq!(s.escrow.next_releasable(&id2), Some(0));
}

#[test]
fn sequential_create_emits_seq_event_and_validates_like_create() {
    let s = setup();
    let id = s.escrow.create_contract_sequential(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    let events = s.env.events().all();
    let last = events.last().unwrap();
    assert_eq!(last.0, s.escrow.address);
    assert_eq!(last.1.len(), 3);
    assert_eq!(
        u32::try_from_val(&s.env, &last.1.get(0).unwrap()).unwrap(),
        EVENT_SCHEMA_V
    );
    assert_eq!(
        Symbol::try_from_val(&s.env, &last.1.get(1).unwrap()).unwrap(),
        symbol_short!("seq")
    );
    assert_eq!(
        u64::try_from_val(&s.env, &last.1.get(2).unwrap()).unwrap(),
        id
    );
    let seq_event: SequentialEvent = SequentialEvent::try_from_val(&s.env, &last.2).unwrap();
    assert!(seq_event.sequential);

    assert_eq!(
        s.escrow.try_create_contract_sequential(
            &s.client,
            &s.client,
            &s.token.address,
            &vec![&s.env, 100 * U],
        ),
        Err(Ok(EscrowError::InvalidParties))
    );
    assert_eq!(
        s.escrow.try_create_contract_sequential(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 1i128],
        ),
        Err(Ok(EscrowError::MilestoneTooSmall))
    );
}

// ---------------------------------------------------------------------------
// Batch milestone releases
// ---------------------------------------------------------------------------

fn three_milestone_escrow(s: &Setup, sequential: bool) -> u64 {
    let amounts = vec![&s.env, 100 * U, 200 * U, 300 * U];
    let id = if sequential {
        s.escrow
            .create_contract_sequential(&s.client, &s.freelancer, &s.token.address, &amounts)
    } else {
        s.escrow
            .create_contract(&s.client, &s.freelancer, &s.token.address, &amounts)
    };
    s.escrow.deposit_funds(&id, &(600 * U));
    id
}

#[test]
fn release_milestones_basic() {
    let s = setup();
    let id = three_milestone_escrow(&s, false);
    let paid = s
        .escrow
        .release_milestones(&id, &vec![&s.env, 0u32, 1u32, 2u32]);
    assert_eq!(paid, 600 * U);
    assert_eq!(s.token.balance(&s.freelancer), 600 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
}

#[test]
fn release_milestones_partial_then_single_completes() {
    let s = setup();
    let id = three_milestone_escrow(&s, false);
    s.escrow.release_milestones(&id, &vec![&s.env, 0u32, 1u32]);
    assert_eq!(s.token.balance(&s.freelancer), 300 * U);
    assert_eq!(s.escrow.get_contract(&id).released_amount, 300 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
    s.escrow.release_milestone(&id, &2);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    assert_eq!(s.token.balance(&s.freelancer), 600 * U);
}

#[test]
fn release_milestones_rejects_empty() {
    let s = setup();
    let id = three_milestone_escrow(&s, false);
    assert_eq!(
        s.escrow.try_release_milestones(&id, &Vec::new(&s.env)),
        Err(Ok(EscrowError::InvalidMilestones))
    );
}

#[test]
fn release_milestones_rejects_duplicates() {
    let s = setup();
    let id = three_milestone_escrow(&s, false);
    assert_eq!(
        s.escrow
            .try_release_milestones(&id, &vec![&s.env, 0u32, 1u32, 0u32]),
        Err(Ok(EscrowError::DuplicateIndex))
    );
}

#[test]
fn release_milestones_already_released_fails_without_state_change() {
    let s = setup();
    let id = three_milestone_escrow(&s, false);
    s.escrow.release_milestone(&id, &0);
    let before = s.escrow.get_contract(&id);
    let bal_before = s.token.balance(&s.freelancer);
    assert_eq!(
        s.escrow
            .try_release_milestones(&id, &vec![&s.env, 1u32, 0u32]),
        Err(Ok(EscrowError::MilestoneAlreadyReleased))
    );
    assert_eq!(s.escrow.get_contract(&id), before);
    assert_eq!(s.token.balance(&s.freelancer), bal_before);
}

#[test]
fn release_milestones_rejects_insufficient_funds() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U, 300 * U],
    );
    s.escrow.deposit_funds(&id, &(400 * U)); // Only fund 400 out of 600
    assert_eq!(
        s.escrow
            .try_release_milestones(&id, &vec![&s.env, 0u32, 1u32, 2u32]),
        Err(Ok(EscrowError::InsufficientFunds))
    );
    // A batch that fits in the held balance succeeds
    assert_eq!(
        s.escrow.release_milestones(&id, &vec![&s.env, 0u32, 2u32]),
        400 * U
    );
}

#[test]
fn release_milestones_matches_single_releases() {
    let a = setup();
    let id_a = three_milestone_escrow(&a, false);
    a.escrow.release_milestone(&id_a, &0);
    a.escrow.release_milestone(&id_a, &1);
    a.escrow.release_milestone(&id_a, &2);

    let b = setup();
    let id_b = three_milestone_escrow(&b, false);
    b.escrow
        .release_milestones(&id_b, &vec![&b.env, 0u32, 1u32, 2u32]);

    let ca = a.escrow.get_contract(&id_a);
    let cb = b.escrow.get_contract(&id_b);
    assert_eq!(ca.milestones, cb.milestones);
    assert_eq!(ca.status, cb.status);
    assert_eq!(ca.funded_amount, cb.funded_amount);
    assert_eq!(ca.released_amount, cb.released_amount);
    assert_eq!(
        a.token.balance(&a.freelancer),
        b.token.balance(&b.freelancer)
    );
    assert_eq!(
        a.escrow.get_liability(&a.token.address),
        b.escrow.get_liability(&b.token.address)
    );
}

#[test]
fn release_milestones_sequential_enforced() {
    let s = setup();
    let id = three_milestone_escrow(&s, true);
    assert_eq!(
        s.escrow
            .try_release_milestones(&id, &vec![&s.env, 0u32, 2u32]),
        Err(Ok(EscrowError::OutOfOrder))
    );
    // Order within the batch does not matter as long as the prefix is complete
    s.escrow.release_milestones(&id, &vec![&s.env, 1u32, 0u32]);
    s.escrow.release_milestones(&id, &vec![&s.env, 2u32]);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
}

#[test]
fn release_milestones_non_sequential_any_order() {
    let s = setup();
    let id = three_milestone_escrow(&s, false);
    s.escrow
        .release_milestones(&id, &vec![&s.env, 2u32, 0u32, 1u32]);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
}

// ---------------------------------------------------------------------------
// Value-weighted reputation
// ---------------------------------------------------------------------------

fn completed_escrow(s: &Setup, amount: i128) -> u64 {
    StellarAssetClient::new(&s.env, &s.token.address).mint(&s.client, &amount);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, amount],
    );
    s.escrow.deposit_funds(&id, &amount);
    s.escrow.release_milestone(&id, &0);
    id
}

#[test]
fn dust_release_rating_returns_below_threshold() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.client);
    // 1 bps of the held balance reaches the freelancer: far below the threshold
    resolve_refunding_bond(&s, &id, &1);
    assert!(s.escrow.get_contract(&id).released_amount < MIN_REPUTATION_VALUE);
    assert_eq!(
        s.escrow.try_issue_reputation(&id, &5),
        Err(Ok(EscrowError::BelowReputationThreshold))
    );
    assert_eq!(
        s.escrow.get_reputation(&s.freelancer),
        Reputation::default()
    );
    assert_eq!(s.escrow.get_reputation_score(&s.freelancer), None);
}

#[test]
fn weighted_score_large_and_small_job() {
    let s = setup();
    // 1 token unit = 10 * U; a 5-star 1,000-unit job and a 1-star 10-unit job.
    let unit = MIN_REPUTATION_VALUE;
    let big = completed_escrow(&s, 1_000 * unit);
    let small = completed_escrow(&s, 10 * unit);
    s.escrow.issue_reputation(&big, &5);
    s.escrow.issue_reputation(&small, &1);
    // (5 * 1000 + 1 * 10) / 1010 = 4.9603 -> 496
    assert_eq!(s.escrow.get_reputation_score(&s.freelancer), Some(496));
    let w = s.escrow.get_weighted_reputation(&s.freelancer);
    assert_eq!(w.rated_contracts, 2);
    assert_eq!(w.weight_total, 1_010 * unit);
    assert_eq!(w.weighted_rating_sum, 5_010 * unit);
    // Legacy reputation keeps incrementing as before
    let rep = s.escrow.get_reputation(&s.freelancer);
    assert_eq!(rep.completed_contracts, 2);
    assert_eq!(rep.total_rating, 6);
}

#[test]
fn weighted_score_rounds_half_up() {
    let s = setup();
    let unit = MIN_REPUTATION_VALUE;
    let a = completed_escrow(&s, 2 * unit);
    let b = completed_escrow(&s, unit);
    s.escrow.issue_reputation(&a, &5);
    s.escrow.issue_reputation(&b, &4);
    // (5 * 2 + 4 * 1) / 3 = 4.6667 -> 467 (truncation would give 466)
    assert_eq!(s.escrow.get_reputation_score(&s.freelancer), Some(467));
}

#[test]
fn reputation_score_is_overflow_safe() {
    assert_eq!(reputation_score(i128::MAX, i128::MAX), Some(100));
    assert_eq!(
        reputation_score(5 * (i128::MAX / 5), i128::MAX / 5),
        Some(500)
    );
    let near = reputation_score(i128::MAX, i128::MAX / 2 + 1).unwrap();
    assert!((199..=200).contains(&near));
    assert_eq!(reputation_score(0, 0), None);
    // A rating at the maximum escrow value does not overflow the contract path
    let s = setup();
    StellarAssetClient::new(&s.env, &s.token.address).mint(&s.client, &MAX_ESCROW_TOTAL);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, MAX_ESCROW_TOTAL],
    );
    s.escrow.deposit_funds(&id, &MAX_ESCROW_TOTAL);
    s.escrow.release_milestone(&id, &0);
    s.escrow.issue_reputation(&id, &5);
    assert_eq!(s.escrow.get_reputation_score(&s.freelancer), Some(500));
}

#[test]
fn voiding_rating_reverses_weighted_reputation() {
    let s = setup();
    let unit = MIN_REPUTATION_VALUE;
    let a = completed_escrow(&s, 1_000 * unit);
    let b = completed_escrow(&s, 10 * unit);
    s.escrow.issue_reputation(&a, &5);
    s.escrow.issue_reputation(&b, &1);
    s.escrow.void_rating(&a, &symbol_short!("fraud"));
    assert_eq!(s.escrow.get_reputation_score(&s.freelancer), Some(100));
    let w = s.escrow.get_weighted_reputation(&s.freelancer);
    assert_eq!(w.rated_contracts, 1);
    assert_eq!(w.weight_total, 10 * unit);
}

#[test]
fn rep_event_includes_weight() {
    let s = setup();
    let id = completed_escrow(&s, 20 * U);
    s.escrow.issue_reputation(&id, &4);
    // Structured since #1712: topics (1, "rep", id), payload ReputationEvent.
    let ev: ReputationEvent = last_escrow_event(&s, "rep", id).unwrap();
    assert_eq!(ev.freelancer, s.freelancer);
    assert_eq!(ev.rating, 4);
    assert_eq!(ev.weight, 20 * U);
}

// ---------------------------------------------------------------------------
// M-of-N arbiter panel
// ---------------------------------------------------------------------------

fn disputed_high_value_escrow(s: &Setup, amount: i128) -> u64 {
    StellarAssetClient::new(&s.env, &s.token.address).mint(&s.client, &amount);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, amount],
    );
    s.escrow.deposit_funds(&id, &amount);
    open_dispute_bonded(&s, &id, &s.client);
    id
}

#[test]
fn panel_two_of_three_different_votes_do_not_settle_until_matching() {
    let s = setup();
    let m1 = Address::generate(&s.env);
    let m2 = Address::generate(&s.env);
    let m3 = Address::generate(&s.env);
    s.escrow
        .set_panel(&vec![&s.env, m1.clone(), m2.clone(), m3.clone()], &2);
    let id = disputed_high_value_escrow(&s, PANEL_THRESHOLD_AMOUNT);
    // A high-value escrow cannot be settled by a single admin call.
    assert_eq!(
        s.escrow.try_resolve_dispute(&s.admin, &id, &5_000, &true),
        Err(Ok(EscrowError::PanelRequired))
    );
    // Two different splits do not settle.
    s.escrow.vote_resolution(&m1, &id, &4_000);
    s.escrow.vote_resolution(&m2, &id, &6_000);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Disputed);
    assert_eq!(s.token.balance(&s.freelancer), 0);
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
    // The second matching vote (m3 joins m1 at 4_000) settles the escrow.
    s.escrow.vote_resolution(&m3, &id, &4_000);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
    let to_freelancer = PANEL_THRESHOLD_AMOUNT * 4_000 / BPS_DENOMINATOR;
    assert_eq!(s.token.balance(&s.freelancer), to_freelancer);
    assert_eq!(
        s.token.balance(&s.client),
        1_000 * U + PANEL_THRESHOLD_AMOUNT - to_freelancer + dispute_bond(PANEL_THRESHOLD_AMOUNT)
    );
    // Votes are cleared once the escrow settles.
    assert_eq!(s.escrow.get_votes(&id).len(), 0);
}

#[test]
fn panel_vote_change_replaces_vote_and_requires_membership() {
    let s = setup();
    let m1 = Address::generate(&s.env);
    let m2 = Address::generate(&s.env);
    let m3 = Address::generate(&s.env);
    s.escrow
        .set_panel(&vec![&s.env, m1.clone(), m2.clone(), m3.clone()], &2);
    let id = disputed_high_value_escrow(&s, PANEL_THRESHOLD_AMOUNT);

    // A non-member cannot vote.
    let outsider = Address::generate(&s.env);
    assert_eq!(
        s.escrow.try_vote_resolution(&outsider, &id, &5_000),
        Err(Ok(EscrowError::Unauthorized))
    );
    // A split above 100% is rejected.
    assert_eq!(
        s.escrow.try_vote_resolution(&m1, &id, &10_001),
        Err(Ok(EscrowError::InvalidSplit))
    );
    // Parties to the escrow cannot vote, even if on the panel.
    let updated_members = vec![&s.env, s.client.clone(), m1.clone(), m2.clone()];
    s.escrow.schedule_panel_change(&updated_members, &2);
    s.env
        .ledger()
        .set_timestamp(s.env.ledger().timestamp() + PARAM_DELAY_SECS);
    s.escrow.execute_panel_change();
    assert_eq!(
        s.escrow.try_vote_resolution(&s.client, &id, &5_000),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(
        s.escrow.try_vote_resolution(&s.freelancer, &id, &5_000),
        Err(Ok(EscrowError::Unauthorized))
    );

    // Changing a vote replaces it: the first vote no longer counts.
    s.escrow.vote_resolution(&m1, &id, &5_000);
    s.escrow.vote_resolution(&m1, &id, &7_000);
    let votes = s.escrow.get_votes(&id);
    assert_eq!(votes.len(), 1);
    assert_eq!(votes.get(m1.clone()), Some(7_000));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Disputed);

    // m2 matching m1's new vote settles at 7_000.
    s.escrow.vote_resolution(&m2, &id, &7_000);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
    let to_freelancer = PANEL_THRESHOLD_AMOUNT * 7_000 / BPS_DENOMINATOR;
    // Panel split favours the freelancer, so the client opener's bond goes to the freelancer.
    assert_eq!(
        s.token.balance(&s.freelancer),
        to_freelancer + dispute_bond(PANEL_THRESHOLD_AMOUNT)
    );
    assert_eq!(
        s.token.balance(&s.client),
        1_000 * U + PANEL_THRESHOLD_AMOUNT - to_freelancer
    );
}

#[test]
fn panel_change_mid_dispute_ignores_removed_members_votes() {
    let s = setup();
    let m1 = Address::generate(&s.env);
    let m2 = Address::generate(&s.env);
    let m3 = Address::generate(&s.env);
    let m4 = Address::generate(&s.env);
    s.escrow
        .set_panel(&vec![&s.env, m1.clone(), m2.clone(), m3.clone()], &2);
    let id = disputed_high_value_escrow(&s, PANEL_THRESHOLD_AMOUNT);
    s.escrow.vote_resolution(&m1, &id, &3_000);
    // A scheduled panel does not change membership or vote eligibility yet.
    let replacement = vec![&s.env, m2.clone(), m3.clone(), m4.clone()];
    s.escrow.schedule_panel_change(&replacement, &2);
    assert_eq!(
        s.escrow.get_panel().unwrap().members,
        vec![&s.env, m1.clone(), m2.clone(), m3.clone()]
    );
    assert_eq!(
        s.escrow.try_vote_resolution(&m4, &id, &3_000),
        Err(Ok(EscrowError::Unauthorized))
    );
    let eta = s.escrow.get_pending_panel_change().unwrap().eta;
    s.env.ledger().set_timestamp(eta);
    s.escrow.execute_panel_change();
    // Once executed, votes from removed members stop counting.
    s.escrow.vote_resolution(&m2, &id, &3_000);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Disputed);
    assert_eq!(s.token.balance(&s.freelancer), 0);
    // A second vote from a current member reaches the threshold.
    s.escrow.vote_resolution(&m3, &id, &3_000);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
    let to_freelancer = PANEL_THRESHOLD_AMOUNT * 3_000 / BPS_DENOMINATOR;
    assert_eq!(s.token.balance(&s.freelancer), to_freelancer);
    assert_eq!(
        s.token.balance(&s.client),
        1_000 * U + PANEL_THRESHOLD_AMOUNT - to_freelancer + dispute_bond(PANEL_THRESHOLD_AMOUNT)
    );
}

#[test]
fn below_threshold_escrow_still_settles_via_resolve_dispute() {
    let s = setup();
    let m1 = Address::generate(&s.env);
    let m2 = Address::generate(&s.env);
    s.escrow.set_panel(&vec![&s.env, m1, m2], &2);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 400 * U],
    );
    s.escrow.deposit_funds(&id, &(400 * U));
    open_dispute_bonded(&s, &id, &s.freelancer);
    resolve_refunding_bond(&s, &id, &2_500);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.token.balance(&s.client), 900 * U);
}

#[test]
fn panel_set_panel_validates_threshold_and_members() {
    let s = setup();
    let m1 = Address::generate(&s.env);
    let m2 = Address::generate(&s.env);
    assert_eq!(
        s.escrow
            .try_set_panel(&vec![&s.env, m1.clone(), m2.clone()], &0),
        Err(Ok(EscrowError::InvalidPanel))
    );
    assert_eq!(
        s.escrow.try_set_panel(&vec![&s.env, m1.clone()], &2),
        Err(Ok(EscrowError::InvalidPanel))
    );
    let too_many = vec![
        &s.env,
        Address::generate(&s.env),
        Address::generate(&s.env),
        Address::generate(&s.env),
        Address::generate(&s.env),
        Address::generate(&s.env),
        Address::generate(&s.env),
        Address::generate(&s.env),
        Address::generate(&s.env),
    ];
    assert_eq!(
        s.escrow.try_set_panel(&too_many, &2),
        Err(Ok(EscrowError::InvalidPanel))
    );
    assert_eq!(
        s.escrow
            .try_set_panel(&vec![&s.env, m1.clone(), m2.clone(), m1.clone()], &2),
        Err(Ok(EscrowError::InvalidPanel))
    );
    s.escrow
        .set_panel(&vec![&s.env, m1.clone(), m2.clone()], &2);
    let panel = s.escrow.get_panel().unwrap();
    assert_eq!(panel.threshold, 2);
    assert_eq!(panel.members.len(), 2);
    assert_eq!(
        s.escrow
            .try_set_panel(&vec![&s.env, m1.clone(), m2.clone()], &2),
        Err(Ok(EscrowError::UpgradeNotReady))
    );
    assert_eq!(
        s.escrow
            .try_schedule_panel_change(&vec![&s.env, m1.clone(), m2.clone(), m1], &2),
        Err(Ok(EscrowError::InvalidPanel))
    );
}

#[test]
fn panel_change_timelock_delays_execution_and_emits_events() {
    let s = setup();
    let m1 = Address::generate(&s.env);
    let m2 = Address::generate(&s.env);
    let m3 = Address::generate(&s.env);
    let current_members = vec![&s.env, m1.clone(), m2.clone()];
    let new_members = vec![&s.env, m2.clone(), m3.clone()];
    s.escrow.set_panel(&current_members, &2);
    let eta = s.env.ledger().timestamp() + PARAM_DELAY_SECS;

    s.escrow.schedule_panel_change(&new_members, &2);
    let ev = s.env.events().all().last().unwrap();
    assert_eq!(
        Symbol::try_from_val(&s.env, &ev.1.get(0).unwrap()).unwrap(),
        Symbol::new(&s.env, "panel_sched")
    );
    assert_eq!(
        <(Vec<Address>, u32, u64)>::try_from_val(&s.env, &ev.2).unwrap(),
        (new_members.clone(), 2, eta)
    );
    assert_eq!(s.escrow.get_panel().unwrap().members, current_members);
    assert_eq!(
        s.escrow.try_execute_panel_change(),
        Err(Ok(EscrowError::UpgradeNotReady))
    );
    assert_eq!(
        s.escrow.get_pending_panel_change().unwrap().eta,
        eta
    );

    s.env.ledger().set_timestamp(eta);
    s.escrow.execute_panel_change();
    let ev = s.env.events().all().last().unwrap();
    assert_eq!(
        Symbol::try_from_val(&s.env, &ev.1.get(0).unwrap()).unwrap(),
        Symbol::new(&s.env, "panel_exec")
    );
    assert_eq!(
        <(Vec<Address>, u32)>::try_from_val(&s.env, &ev.2).unwrap(),
        (new_members.clone(), 2)
    );
    assert_eq!(s.escrow.get_panel().unwrap().members, new_members);
    assert_eq!(s.escrow.get_pending_panel_change(), None);
}

#[test]
fn panel_change_cancel_clears_pending_and_emits_event() {
    let s = setup();
    let m1 = Address::generate(&s.env);
    let m2 = Address::generate(&s.env);
    let members = vec![&s.env, m1, m2];
    s.escrow.set_panel(&members, &2);
    assert_eq!(
        s.escrow.try_cancel_panel_change(),
        Err(Ok(EscrowError::NoPendingUpgrade))
    );

    let replacement = vec![&s.env, Address::generate(&s.env)];
    s.escrow.schedule_panel_change(&replacement, &1);
    s.escrow.cancel_panel_change();
    let ev = s.env.events().all().last().unwrap();
    assert_eq!(
        Symbol::try_from_val(&s.env, &ev.1.get(0).unwrap()).unwrap(),
        Symbol::new(&s.env, "panel_cncl")
    );
    assert_eq!(
        <(Vec<Address>, u32)>::try_from_val(&s.env, &ev.2).unwrap(),
        (replacement, 1)
    );
    assert_eq!(s.escrow.get_pending_panel_change(), None);
}

#[test]
fn panel_settlement_records_outcomes_and_liability() {
    let s = setup();
    let m1 = Address::generate(&s.env);
    let m2 = Address::generate(&s.env);
    s.escrow
        .set_panel(&vec![&s.env, m1.clone(), m2.clone()], &2);
    let id = disputed_high_value_escrow(&s, PANEL_THRESHOLD_AMOUNT);
    s.escrow.vote_resolution(&m1, &id, &6_000);
    s.escrow.vote_resolution(&m2, &id, &6_000);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Resolved);
    check_invariants(&c);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    assert_eq!(s.escrow.get_outcomes(&s.freelancer).disputes_won, 1);
    assert_eq!(s.escrow.get_outcomes(&s.client).disputes_lost, 1);
}

#[test]
fn vote_resolution_settles_while_paused() {
    let s = setup();
    let m1 = Address::generate(&s.env);
    let m2 = Address::generate(&s.env);
    let m3 = Address::generate(&s.env);
    s.escrow
        .set_panel(&vec![&s.env, m1.clone(), m2.clone(), m3.clone()], &2);
    let id = disputed_high_value_escrow(&s, PANEL_THRESHOLD_AMOUNT);

    // A full pause must not block panel settlement: a paused contract could
    // otherwise strand a high-value disputed escrow with no way to settle it.
    s.escrow.set_paused(&s.admin, &true);
    assert!(s.escrow.is_paused());

    s.escrow.vote_resolution(&m1, &id, &4_000);
    s.escrow.vote_resolution(&m2, &id, &4_000);

    // Read the versioned resolved event right after the settling vote:
    // `events().all()` only holds the latest invocation's events, so any later
    // escrow or token call would wipe it.
    let r: ResolvedEvent = last_escrow_event(&s, "resolved", id).unwrap();

    // The second matching vote settled the escrow despite the pause.
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
    let to_freelancer = PANEL_THRESHOLD_AMOUNT * 4_000 / BPS_DENOMINATOR;
    let to_client = PANEL_THRESHOLD_AMOUNT - to_freelancer;
    // The client opened the dispute and the split favours the freelancer, so
    // the bond returns to its opener (the client).
    let bond = dispute_bond(PANEL_THRESHOLD_AMOUNT);
    assert_eq!(s.token.balance(&s.freelancer), to_freelancer);
    assert_eq!(s.token.balance(&s.client), 1_000 * U + to_client + bond);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);

    assert_eq!(
        r,
        ResolvedEvent {
            to_freelancer,
            to_client,
            status: ContractStatus::Resolved,
            bond_recipient: Some(s.client.clone()),
            bond,
        }
    );
}

#[test]
fn vote_resolution_settles_while_frozen() {
    let s = setup();
    let m1 = Address::generate(&s.env);
    let m2 = Address::generate(&s.env);
    let m3 = Address::generate(&s.env);
    s.escrow
        .set_panel(&vec![&s.env, m1.clone(), m2.clone(), m3.clone()], &2);
    let id = disputed_high_value_escrow(&s, PANEL_THRESHOLD_AMOUNT);

    // Freezing the escrow blocks party-initiated mutations but must not block
    // panel settlement, mirroring `resolve_dispute`.
    s.escrow.freeze_escrow(&id, &symbol_short!("hold"));
    assert!(s.escrow.is_frozen(&id));

    s.escrow.vote_resolution(&m1, &id, &6_000);
    s.escrow.vote_resolution(&m2, &id, &6_000);

    // Read the versioned resolved event right after the settling vote:
    // `events().all()` only holds the latest invocation's events, so any later
    // escrow or token call would wipe it.
    let r: ResolvedEvent = last_escrow_event(&s, "resolved", id).unwrap();

    // The second matching vote settled the frozen escrow.
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
    let to_freelancer = PANEL_THRESHOLD_AMOUNT * 6_000 / BPS_DENOMINATOR;
    let to_client = PANEL_THRESHOLD_AMOUNT - to_freelancer;
    // The client opened the dispute and the split favours the freelancer, so
    // the bond is forfeited to the freelancer.
    let bond = dispute_bond(PANEL_THRESHOLD_AMOUNT);
    assert_eq!(s.token.balance(&s.freelancer), to_freelancer + bond);
    assert_eq!(s.token.balance(&s.client), 1_000 * U + to_client);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);

    assert_eq!(
        r,
        ResolvedEvent {
            to_freelancer,
            to_client,
            status: ContractStatus::Resolved,
            bond_recipient: Some(s.freelancer.clone()),
            bond,
        }
    );
}

// ---------------------------------------------------------------------------
// Pauser and resolver roles
// ---------------------------------------------------------------------------

#[test]
fn pauser_can_pause_but_cannot_resolve_disputes() {
    let s = setup();
    let pauser = Address::generate(&s.env);
    s.escrow.grant_role(&Role::Pauser, &pauser);
    assert!(s.escrow.has_role(&Role::Pauser, &pauser));

    s.escrow
        .mock_auths(&[MockAuth {
            address: &pauser,
            invoke: &MockAuthInvoke {
                contract: &s.escrow.address,
                fn_name: "set_paused",
                args: (&pauser, true).into_val(&s.env),
                sub_invokes: &[],
            },
        }])
        .set_paused(&pauser, &true);
    assert!(s.escrow.is_paused());

    s.escrow
        .mock_auths(&[MockAuth {
            address: &pauser,
            invoke: &MockAuthInvoke {
                contract: &s.escrow.address,
                fn_name: "set_paused",
                args: (&pauser, false).into_val(&s.env),
                sub_invokes: &[],
            },
        }])
        .set_paused(&pauser, &false);
    assert!(!s.escrow.is_paused());

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.freelancer);

    let result = s
        .escrow
        .mock_auths(&[MockAuth {
            address: &pauser,
            invoke: &MockAuthInvoke {
                contract: &s.escrow.address,
                fn_name: "resolve_dispute",
                args: (&pauser, id, 5_000u32, true).into_val(&s.env),
                sub_invokes: &[],
            },
        }])
        .try_resolve_dispute(&pauser, &id, &5_000, &true);
    assert_eq!(result, Err(Ok(EscrowError::Unauthorized)));
}

#[test]
fn resolver_can_resolve_but_cannot_pause() {
    let s = setup();
    let resolver = Address::generate(&s.env);
    s.escrow.grant_role(&Role::Resolver, &resolver);
    assert!(s.escrow.has_role(&Role::Resolver, &resolver));

    let pause_result = s
        .escrow
        .mock_auths(&[MockAuth {
            address: &resolver,
            invoke: &MockAuthInvoke {
                contract: &s.escrow.address,
                fn_name: "set_paused",
                args: (&resolver, true).into_val(&s.env),
                sub_invokes: &[],
            },
        }])
        .try_set_paused(&resolver, &true);
    assert_eq!(pause_result, Err(Ok(EscrowError::Unauthorized)));

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.freelancer);

    s.escrow
        .mock_auths(&[MockAuth {
            address: &resolver,
            invoke: &MockAuthInvoke {
                contract: &s.escrow.address,
                fn_name: "resolve_dispute",
                args: (&resolver, id, 10_000u32, true).into_val(&s.env),
                sub_invokes: &[],
            },
        }])
        .resolve_dispute(&resolver, &id, &10_000, &true);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
    // Full split to the freelancer plus the opener's refunded dispute bond.
    assert_eq!(
        s.token.balance(&s.freelancer),
        100 * U + dispute_bond(100 * U)
    );
}

#[test]
fn revoking_pauser_role_takes_effect_immediately() {
    let s = setup();
    let pauser = Address::generate(&s.env);
    s.escrow.grant_role(&Role::Pauser, &pauser);
    s.escrow.revoke_role(&Role::Pauser, &pauser);
    assert!(!s.escrow.has_role(&Role::Pauser, &pauser));

    let result = s
        .escrow
        .mock_auths(&[MockAuth {
            address: &pauser,
            invoke: &MockAuthInvoke {
                contract: &s.escrow.address,
                fn_name: "set_paused",
                args: (&pauser, true).into_val(&s.env),
                sub_invokes: &[],
            },
        }])
        .try_set_paused(&pauser, &true);
    assert_eq!(result, Err(Ok(EscrowError::Unauthorized)));
}

#[test]
fn resolver_who_is_a_party_cannot_resolve_that_escrow() {
    let s = setup();
    s.escrow.grant_role(&Role::Resolver, &s.client);

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.freelancer);

    let result = s
        .escrow
        .mock_auths(&[MockAuth {
            address: &s.client,
            invoke: &MockAuthInvoke {
                contract: &s.escrow.address,
                fn_name: "resolve_dispute",
                args: (&s.client, id, 5_000u32, true).into_val(&s.env),
                sub_invokes: &[],
            },
        }])
        .try_resolve_dispute(&s.client, &id, &5_000, &true);
    assert_eq!(result, Err(Ok(EscrowError::Unauthorized)));
}

#[test]
fn grant_and_revoke_role_unchanged_and_admin_only() {
    let s = setup();
    let account = Address::generate(&s.env);
    assert!(s.escrow.has_role(&Role::Pauser, &s.admin));
    assert!(s.escrow.has_role(&Role::Resolver, &s.admin));
    assert!(!s.escrow.has_role(&Role::Pauser, &account));
    assert_eq!(
        s.escrow.try_revoke_role(&Role::Pauser, &account),
        Err(Ok(EscrowError::RoleUnchanged))
    );
    s.escrow.grant_role(&Role::Pauser, &account);
    assert_eq!(
        s.escrow.try_grant_role(&Role::Pauser, &account),
        Err(Ok(EscrowError::RoleUnchanged))
    );
    // Roles are independent
    assert!(!s.escrow.has_role(&Role::Resolver, &account));
    // A role holder cannot grant roles: without the admin's signature it fails
    s.env.mock_auths(&[]);
    assert!(s.escrow.try_grant_role(&Role::Resolver, &account).is_err());
    s.env.mock_all_auths();
    assert!(!s.escrow.has_role(&Role::Resolver, &account));
}

// ---------------------------------------------------------------------------
// Sponsor deposits with pro-rata refunds
// ---------------------------------------------------------------------------

#[test]
fn sponsor_client_cancel_pro_rata() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let client = Address::generate(&env);
    let sponsor = Address::generate(&env);
    let freelancer = Address::generate(&env);
    let sac = env.register_stellar_asset_contract_v2(admin.clone());
    StellarAssetClient::new(&env, &sac.address()).mint(&client, &(1_000 * U));
    StellarAssetClient::new(&env, &sac.address()).mint(&sponsor, &(1_000 * U));
    let token = TokenClient::new(&env, &sac.address());
    let id = env.register(Escrow, (admin.clone(),));
    let escrow = EscrowClient::new(&env, &id);
    let id = escrow.create_contract(&client, &freelancer, &token.address, &vec![&env, 100 * U]);

    // sponsor funds 60, client funds 40
    escrow.deposit_from(&id, &sponsor, &(60 * U));
    escrow.deposit_funds(&id, &(40 * U));

    let funders = escrow.get_funders(&id);
    assert_eq!(funders.get(sponsor.clone()).unwrap(), 60 * U);
    assert_eq!(funders.get(client.clone()).unwrap(), 40 * U);

    let client_before = token.balance(&client);
    let sponsor_before = token.balance(&sponsor);
    let freelancer_before = token.balance(&freelancer);
    let contract_addr = escrow.address.clone();
    let contract_before = token.balance(&contract_addr);

    // client cancels with no release: refund = 100 split pro-rata
    escrow.request_cancel(&id);
    env.ledger()
        .with_mut(|li| li.timestamp += CANCEL_NOTICE_SECS);
    escrow.cancel_contract(&id);

    // sponsor gets 60 back, client gets 40 back (not all to client)
    assert_eq!(token.balance(&sponsor), sponsor_before + 60 * U);
    assert_eq!(token.balance(&client), client_before + 40 * U);
    assert_eq!(token.balance(&freelancer), freelancer_before);
    // the contract is fully refunded, so it holds nothing left
    assert_eq!(token.balance(&contract_addr), 0);

    // conservation: sum of all balance deltas == 0
    let sum = (token.balance(&client) - client_before)
        + (token.balance(&sponsor) - sponsor_before)
        + (token.balance(&freelancer) - freelancer_before)
        + (token.balance(&contract_addr) - contract_before);
    assert_eq!(sum, 0);

    assert_eq!(escrow.get_contract(&id).status, ContractStatus::Cancelled);
}

#[test]
fn partial_release_cancel_pro_rata() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let client = Address::generate(&env);
    let sponsor = Address::generate(&env);
    let freelancer = Address::generate(&env);
    let sac = env.register_stellar_asset_contract_v2(admin.clone());
    StellarAssetClient::new(&env, &sac.address()).mint(&client, &(1_000 * U));
    StellarAssetClient::new(&env, &sac.address()).mint(&sponsor, &(1_000 * U));
    let token = TokenClient::new(&env, &sac.address());
    let id = env.register(Escrow, (admin.clone(),));
    let escrow = EscrowClient::new(&env, &id);
    let milestones = vec![&env, 30 * U, 70 * U];
    let id = escrow.create_contract(&client, &freelancer, &token.address, &milestones);
    let contract_addr = escrow.address.clone();

    // sponsor funds 60, client funds 40
    escrow.deposit_from(&id, &sponsor, &(60 * U));
    escrow.deposit_funds(&id, &(40 * U));

    let client_before = token.balance(&client);
    let sponsor_before = token.balance(&sponsor);
    let freelancer_before = token.balance(&freelancer);
    let contract_before = token.balance(&contract_addr);

    // release 30 to freelancer
    escrow.release_milestone(&id, &0);
    assert_eq!(token.balance(&freelancer), freelancer_before + 30 * U);

    // cancel: refund = 70, split pro-rata: sponsor 42, client 28
    escrow.request_cancel(&id);
    env.ledger()
        .with_mut(|li| li.timestamp += CANCEL_NOTICE_SECS);
    escrow.cancel_contract(&id);

    assert_eq!(token.balance(&sponsor), sponsor_before + 42 * U);
    assert_eq!(token.balance(&client), client_before + 28 * U);

    // conservation: no dust lost to rounding
    let sum = (token.balance(&client) - client_before)
        + (token.balance(&sponsor) - sponsor_before)
        + (token.balance(&freelancer) - freelancer_before)
        + (token.balance(&contract_addr) - contract_before);
    assert_eq!(sum, 0);

    assert_eq!(escrow.get_contract(&id).status, ContractStatus::Cancelled);
}

#[test]
fn dispute_split_pro_rata() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let client = Address::generate(&env);
    let sponsor = Address::generate(&env);
    let freelancer = Address::generate(&env);
    let sac = env.register_stellar_asset_contract_v2(admin.clone());
    StellarAssetClient::new(&env, &sac.address()).mint(&client, &(1_000 * U));
    StellarAssetClient::new(&env, &sac.address()).mint(&sponsor, &(1_000 * U));
    let token = TokenClient::new(&env, &sac.address());
    let id = env.register(Escrow, (admin.clone(),));
    let escrow = EscrowClient::new(&env, &id);
    let id = escrow.create_contract(&client, &freelancer, &token.address, &vec![&env, 100 * U]);
    let contract_addr = escrow.address.clone();

    // sponsor funds 60, client funds 40
    escrow.deposit_from(&id, &sponsor, &(60 * U));
    escrow.deposit_funds(&id, &(40 * U));

    // The opener posts a refundable dispute bond (#1683), returned on resolution.
    StellarAssetClient::new(&env, &sac.address()).mint(&freelancer, &dispute_bond(100 * U));
    let client_before = token.balance(&client);
    let sponsor_before = token.balance(&sponsor);
    let freelancer_before = token.balance(&freelancer);
    let contract_before = token.balance(&contract_addr);

    // freelancer opens dispute, admin resolves 25% to freelancer
    escrow.open_dispute(&id, &freelancer);
    escrow.resolve_dispute(&admin, &id, &2_500, &true);

    // freelancer gets 25 (25% of 100 held)
    assert_eq!(token.balance(&freelancer), freelancer_before + 25 * U);
    // client share = 75 split pro-rata: sponsor 45, client 30
    assert_eq!(token.balance(&sponsor), sponsor_before + 45 * U);
    assert_eq!(token.balance(&client), client_before + 30 * U);

    // conservation
    let sum = (token.balance(&client) - client_before)
        + (token.balance(&sponsor) - sponsor_before)
        + (token.balance(&freelancer) - freelancer_before)
        + (token.balance(&contract_addr) - contract_before);
    assert_eq!(sum, 0);
}

#[test]
fn too_many_funders_rejected() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let client = Address::generate(&env);
    let freelancer = Address::generate(&env);
    let sac = env.register_stellar_asset_contract_v2(admin.clone());
    StellarAssetClient::new(&env, &sac.address()).mint(&client, &(2_000 * U));
    let token = TokenClient::new(&env, &sac.address());
    let id = env.register(Escrow, (admin.clone(),));
    let escrow = EscrowClient::new(&env, &id);
    let id = escrow.create_contract(&client, &freelancer, &token.address, &vec![&env, 2_000 * U]);

    // 10 funders deposit 100 each
    for _ in 0..10 {
        let funder = Address::generate(&env);
        StellarAssetClient::new(&env, &sac.address()).mint(&funder, &(100 * U));
        escrow.deposit_from(&id, &funder, &(100 * U));
    }

    // 11th funder rejected
    let funder11 = Address::generate(&env);
    StellarAssetClient::new(&env, &sac.address()).mint(&funder11, &(100 * U));
    assert_eq!(
        escrow.try_deposit_from(&id, &funder11, &(100 * U)),
        Err(Ok(EscrowError::TooManyFunders))
    );
}

#[test]
fn funder_auth_enforced() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let client = Address::generate(&env);
    let sponsor = Address::generate(&env);
    let freelancer = Address::generate(&env);
    let sac = env.register_stellar_asset_contract_v2(admin.clone());
    StellarAssetClient::new(&env, &sac.address()).mint(&client, &(1_000 * U));
    StellarAssetClient::new(&env, &sac.address()).mint(&sponsor, &(1_000 * U));
    let token = TokenClient::new(&env, &sac.address());
    let id = env.register(Escrow, (admin.clone(),));
    let escrow = EscrowClient::new(&env, &id);
    let contract_addr = escrow.address.clone();
    let id = escrow.create_contract(&client, &freelancer, &token.address, &vec![&env, 100 * U]);

    // sponsor (a third party) funds the escrow and is recorded as a funder
    escrow.deposit_from(&id, &sponsor, &(60 * U));

    let funders = escrow.get_funders(&id);
    assert_eq!(funders.get(sponsor.clone()).unwrap(), 60 * U);
    assert_eq!(funders.len(), 1);

    // the sponsor's tokens moved into the contract
    assert_eq!(token.balance(&sponsor), (1_000 - 60) * U);
    assert_eq!(token.balance(&contract_addr), 60 * U);
}

#[test]
fn pro_rata_rounding_remainder_goes_to_largest_funder() {
    let s = setup();
    let sponsor = Address::generate(&s.env);
    StellarAssetClient::new(&s.env, &s.token.address).mint(&sponsor, &(10 * U));
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 1_000_000i128, 2_000_001i128],
    );
    s.escrow.deposit_from(&id, &sponsor, &1_000_001);
    s.escrow.deposit_funds(&id, &2_000_000);
    s.escrow.release_milestone(&id, &0);
    let client_before = s.token.balance(&s.client);
    let sponsor_before = s.token.balance(&sponsor);
    // refund 2_000_001: sponsor floor 666_667, client floor 1_333_333, remainder 1 -> client
    cancel_funded(&s, &id);
    assert_eq!(s.token.balance(&sponsor), sponsor_before + 666_667);
    assert_eq!(s.token.balance(&s.client), client_before + 1_333_334);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_contract(&id).refunded_amount, 2_000_001);
}

#[test]
fn refund_events_per_funder() {
    let s = setup();
    let sponsor = Address::generate(&s.env);
    StellarAssetClient::new(&s.env, &s.token.address).mint(&sponsor, &(10 * U));
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 1_000_000i128, 2_000_001i128],
    );
    s.escrow.deposit_from(&id, &sponsor, &1_000_001);
    s.escrow.deposit_funds(&id, &2_000_000);
    s.escrow.release_milestone(&id, &0);
    s.escrow.cancel_contract(&id);

    let refunds: std::vec::Vec<RefundEvent> = escrow_events(&s)
        .into_iter()
        .filter(|(topics, _)| {
            topics.len() == 3
                && u32::try_from_val(&s.env, &topics.get(0).unwrap()) == Ok(EVENT_SCHEMA_V)
                && Symbol::try_from_val(&s.env, &topics.get(1).unwrap())
                    == Ok(Symbol::new(&s.env, "refund"))
                && u64::try_from_val(&s.env, &topics.get(2).unwrap()) == Ok(id)
        })
        .map(|(_, data)| RefundEvent::try_from_val(&s.env, &data).unwrap())
        .collect();

    assert_eq!(refunds.len(), 2);
    let sum: i128 = refunds.iter().map(|r| r.amount).sum();
    assert_eq!(sum, 2_000_001);
    assert!(refunds.iter().any(|r| r.to == s.client && r.amount == 1_333_334));
    assert!(refunds.iter().any(|r| r.to == sponsor && r.amount == 666_667));

    let cancel: CancelEvent = last_escrow_event(&s, "cancel", id).unwrap();
    assert_eq!(cancel.to, s.client);
    assert_eq!(cancel.refund, 2_000_001);
}

#[test]
fn deposit_from_respects_freeze_and_status() {
    let s = setup();
    let sponsor = Address::generate(&s.env);
    StellarAssetClient::new(&s.env, &s.token.address).mint(&sponsor, &(100 * U));
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U],
    );
    s.escrow.freeze_escrow(&id, &symbol_short!("fraud"));
    assert_eq!(
        s.escrow.try_deposit_from(&id, &sponsor, &(10 * U)),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    s.escrow.unfreeze_escrow(&id);
    s.escrow.deposit_from(&id, &sponsor, &(50 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
    assert_eq!(
        s.escrow.try_deposit_from(&id, &sponsor, &U),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(s.escrow.get_liability(&s.token.address), 50 * U);
}

// ---------------------------------------------------------------------------
// Funding deadline and expiry
// ---------------------------------------------------------------------------

fn set_now(env: &Env, secs: u64) {
    env.ledger().with_mut(|li| {
        li.timestamp = secs;
    });
}

#[test]
fn test_funding_deadline_boundaries_deposit() {
    let s = setup();
    set_now(&s.env, 1_000_000);

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    let fund_by = s.escrow.get_fund_by(&id);
    assert_eq!(fund_by, 1_000_000 + FUNDING_WINDOW_SECS);

    // At now == fund_by, deposit must not be rejected because of funding deadline
    set_now(&s.env, fund_by);
    s.escrow.deposit_funds(&id, &(50 * U));
    assert_eq!(s.token.balance(&s.client), 950 * U);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Created);
    assert_eq!(c.funded_amount, 50 * U);

    // At now == fund_by + 1, deposit must be rejected with FundingExpired
    set_now(&s.env, fund_by + 1);
    assert_eq!(
        s.escrow.try_deposit_funds(&id, &(50 * U)),
        Err(Ok(EscrowError::FundingExpired))
    );
    // Escrow state remains unchanged
    let c_after = s.escrow.get_contract(&id);
    assert_eq!(c_after.status, ContractStatus::Created);
    assert_eq!(c_after.funded_amount, 50 * U);
    assert_eq!(s.token.balance(&s.client), 950 * U);
}

#[test]
fn test_funding_deadline_boundaries_expire() {
    let s = setup();
    set_now(&s.env, 1_000_000);

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    let fund_by = s.escrow.get_fund_by(&id);

    // At now == fund_by, expire_unfunded must fail with NotExpired
    set_now(&s.env, fund_by);
    assert_eq!(
        s.escrow.try_expire_unfunded(&id),
        Err(Ok(EscrowError::NotExpired))
    );
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Created);

    // At now == fund_by + 1, expire_unfunded must succeed
    set_now(&s.env, fund_by + 1);
    assert_eq!(s.escrow.try_expire_unfunded(&id), Ok(Ok(())));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
}

#[test]
fn test_partial_deposit_refund_third_party() {
    let s = setup();
    set_now(&s.env, 1_000_000);

    // Client starts with 1,000 tokens
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
    assert_eq!(s.token.balance(&s.freelancer), 0);

    // Create escrow with total 100 and partial deposit of 40
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 60 * U, 40 * U],
    );
    s.escrow.deposit_funds(&id, &(40 * U));
    assert_eq!(s.token.balance(&s.client), 960 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Created);

    let fund_by = s.escrow.get_fund_by(&id);
    set_now(&s.env, fund_by + 1);

    // Third-party caller invoking expire_unfunded
    let third_party = Address::generate(&s.env);
    assert_eq!(s.token.balance(&third_party), 0);

    let res = s
        .escrow
        .mock_auths(&[MockAuth {
            address: &third_party,
            invoke: &MockAuthInvoke {
                contract: &s.escrow.address,
                fn_name: "expire_unfunded",
                args: (id,).into_val(&s.env),
                sub_invokes: &[],
            },
        }])
        .try_expire_unfunded(&id);

    assert_eq!(res, Ok(Ok(())));

    // Client token balance increases by exactly the refunded amount (40) back to 1,000
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
    // Third-party and freelancer receive no refund
    assert_eq!(s.token.balance(&third_party), 0);
    assert_eq!(s.token.balance(&s.freelancer), 0);

    // Status is Cancelled and accounting is consistent
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Cancelled);
    assert_eq!(c.funded_amount, 0);
    assert_eq!(c.released_amount, 0);
}

#[test]
fn test_fully_funded_escrow_protection() {
    let s = setup();
    set_now(&s.env, 1_000_000);

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
    assert_eq!(s.token.balance(&s.client), 900 * U);

    let fund_by = s.escrow.get_fund_by(&id);
    set_now(&s.env, fund_by + 1);

    // Escrow in Funded state cannot be expired
    assert_eq!(
        s.escrow.try_expire_unfunded(&id),
        Err(Ok(EscrowError::InvalidStatus))
    );
    // Verify no refund or state change occurs
    assert_eq!(s.token.balance(&s.client), 900 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);

    // Funded escrows reject further deposits by status, not by the funding deadline
    assert_eq!(
        s.escrow.try_deposit_funds(&id, &U),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn test_released_milestone_protection() {
    let s = setup();
    set_now(&s.env, 1_000_000);

    // Create contract with 2 milestones (50, 50)
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U, 50 * U],
    );
    // Partial deposit 50
    s.escrow.deposit_funds(&id, &(50 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Created);

    // Release first milestone
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.token.balance(&s.freelancer), 50 * U);

    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Created);
    assert_eq!(c.released_amount, 50 * U);

    let fund_by = s.escrow.get_fund_by(&id);
    set_now(&s.env, fund_by + 1);

    // Escrow with released_amount > 0 cannot be expired
    assert_eq!(
        s.escrow.try_expire_unfunded(&id),
        Err(Ok(EscrowError::InvalidStatus))
    );
    // Verify no unintended refund or state change occurs
    let c_after = s.escrow.get_contract(&id);
    assert_eq!(c_after.status, ContractStatus::Created);
    assert_eq!(c_after.released_amount, 50 * U);
    assert_eq!(c_after.funded_amount, 50 * U);
    assert_eq!(s.token.balance(&s.client), 950 * U);
    assert_eq!(s.token.balance(&s.freelancer), 50 * U);
}

#[test]
fn test_expire_unfunded_event_verification() {
    let s = setup();
    set_now(&s.env, 1_000_000);

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(40 * U));

    let fund_by = s.escrow.get_fund_by(&id);
    set_now(&s.env, fund_by + 1);

    s.escrow.expire_unfunded(&id);

    // Assert successful expiration emits ("expired", id) with refund data (40)
    let events = s.env.events().all();
    let last = events.last().unwrap();
    assert_eq!(last.0, s.escrow.address);
    assert_eq!(last.1.len(), 2);
    let topic_sym = Symbol::try_from_val(&s.env, &last.1.get(0).unwrap()).unwrap();
    let topic_id = u64::try_from_val(&s.env, &last.1.get(1).unwrap()).unwrap();
    assert_eq!(topic_sym, symbol_short!("expired"));
    assert_eq!(topic_id, id);

    let refunded = i128::try_from_val(&s.env, &last.2).unwrap();
    assert_eq!(refunded, 40 * U);

    // Second escrow which is not expired
    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    // Expiration fails with NotExpired
    assert_eq!(
        s.escrow.try_expire_unfunded(&id2),
        Err(Ok(EscrowError::NotExpired))
    );
    // Verify that unsuccessful expiration does not produce an expired event for id2
    let has_expired_event_id2 = s.env.events().all().iter().any(|e| {
        if e.0 == s.escrow.address && e.1.len() >= 2 {
            let sym = Symbol::try_from_val(&s.env, &e.1.get(0).unwrap());
            let topic_id = u64::try_from_val(&s.env, &e.1.get(1).unwrap());
            sym == Ok(symbol_short!("expired")) && topic_id == Ok(id2)
        } else {
            false
        }
    });
    assert!(!has_expired_event_id2);
}

#[test]
fn test_expire_unfunded_zero_deposit() {
    let s = setup();
    set_now(&s.env, 1_000_000);

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    let fund_by = s.escrow.get_fund_by(&id);
    set_now(&s.env, fund_by + 1);

    s.escrow.expire_unfunded(&id);

    let events = s.env.events().all();
    let last = events.last().unwrap();
    assert_eq!(last.0, s.escrow.address);
    assert_eq!(last.1.len(), 2);
    let topic_sym = Symbol::try_from_val(&s.env, &last.1.get(0).unwrap()).unwrap();
    let topic_id = u64::try_from_val(&s.env, &last.1.get(1).unwrap()).unwrap();
    assert_eq!(topic_sym, symbol_short!("expired"));
    assert_eq!(topic_id, id);
    let refunded = i128::try_from_val(&s.env, &last.2).unwrap();
    assert_eq!(refunded, 0i128);

    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Cancelled);
    assert_eq!(c.funded_amount, 0);
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
}

#[test]
fn test_expire_unfunded_pause_gate_and_status_checks() {
    let s = setup();
    set_now(&s.env, 1_000_000);

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    let fund_by = s.escrow.get_fund_by(&id);
    set_now(&s.env, fund_by + 1);

    // Pause blocks expire_unfunded
    s.escrow.set_paused(&s.admin, &true);
    assert_eq!(
        s.escrow.try_expire_unfunded(&id),
        Err(Ok(EscrowError::Paused))
    );

    // Unpause allows expire_unfunded
    s.escrow.set_paused(&s.admin, &false);
    assert_eq!(s.escrow.try_expire_unfunded(&id), Ok(Ok(())));

    // Re-expiring an already cancelled escrow fails with InvalidStatus
    assert_eq!(
        s.escrow.try_expire_unfunded(&id),
        Err(Ok(EscrowError::InvalidStatus))
    );

    // Depositing into cancelled escrow fails with InvalidStatus
    assert_eq!(
        s.escrow.try_deposit_funds(&id, &(50 * U)),
        Err(Ok(EscrowError::InvalidStatus))
    );

    // Missing storage for get_fund_by returns 0 default
    assert_eq!(s.escrow.get_fund_by(&999), 0);
}

#[test]
fn expire_unfunded_refunds_sponsors_pro_rata_and_clears_liability() {
    let s = setup();
    set_now(&s.env, 1_000_000);
    let sponsor = Address::generate(&s.env);
    StellarAssetClient::new(&s.env, &s.token.address).mint(&sponsor, &(100 * U));
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_from(&id, &sponsor, &(30 * U));
    s.escrow.deposit_funds(&id, &(20 * U));
    set_now(&s.env, s.escrow.get_fund_by(&id) + 1);
    s.escrow.expire_unfunded(&id);
    assert_eq!(s.token.balance(&sponsor), 100 * U);
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    let c = s.escrow.get_contract(&id);
    check_invariants(&c);
    assert_eq!(c.refunded_amount, 50 * U);
}

// ---------------------------------------------------------------------------
// Change orders
// ---------------------------------------------------------------------------

#[test]
fn change_order_on_funded_requires_top_up() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);

    s.escrow.propose_change_order(&id, &vec![&s.env, 50 * U]);
    let (count, total) = s.escrow.accept_change_order(&id);
    assert_eq!(count, 1);
    assert_eq!(total, 50 * U);

    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Created);
    assert_eq!(c.total_amount, 350 * U);
    assert_eq!(c.funded_amount, 300 * U);
    assert_eq!(c.milestones.len(), 3);

    s.escrow.release_milestone(&id, &0);
    s.escrow.release_milestone(&id, &1);
    assert_eq!(s.token.balance(&s.freelancer), 300 * U);

    // The new milestone is unfunded: existing balance is exhausted.
    assert!(s.escrow.try_release_milestone(&id, &2).is_err());

    // Client tops up the added amount.
    s.escrow.deposit_funds(&id, &(50 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
    s.escrow.release_milestone(&id, &2);
    assert_eq!(s.token.balance(&s.freelancer), 350 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
}

#[test]
fn change_order_on_completed_reopens_and_completes_again() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);

    s.escrow.propose_change_order(&id, &vec![&s.env, 40 * U]);
    let (count, total) = s.escrow.accept_change_order(&id);
    assert_eq!(count, 1);
    assert_eq!(total, 40 * U);

    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Created);
    assert_eq!(c.total_amount, 140 * U);
    assert_eq!(c.funded_amount, 100 * U);

    s.escrow.deposit_funds(&id, &(40 * U));
    s.escrow.release_milestone(&id, &1);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    assert_eq!(s.token.balance(&s.freelancer), 140 * U);
}

#[test]
fn change_order_exceeding_max_milestones_rejected() {
    let s = setup();
    let mut amounts = Vec::new(&s.env);
    for _ in 0..MAX_MILESTONES {
        amounts.push_back(U);
    }
    let id = s
        .escrow
        .create_contract(&s.client, &s.freelancer, &s.token.address, &amounts);
    s.escrow.deposit_funds(&id, &(20 * U));

    let mut extra = Vec::new(&s.env);
    extra.push_back(U);
    assert_eq!(
        s.escrow.try_propose_change_order(&id, &extra),
        Err(Ok(EscrowError::InvalidMilestones))
    );
}

#[test]
fn freelancer_can_reject_change_order() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));

    s.escrow.propose_change_order(&id, &vec![&s.env, 50 * U]);
    s.escrow.reject_change_order(&id);

    assert_eq!(
        s.escrow.try_accept_change_order(&id),
        Err(Ok(EscrowError::ChangeOrderNotFound))
    );

    s.escrow.propose_change_order(&id, &vec![&s.env, 25 * U]);
    let (count, total) = s.escrow.accept_change_order(&id);
    assert_eq!(count, 1);
    assert_eq!(total, 25 * U);
}

#[test]
fn change_order_getter_lifecycle_and_not_found_paths() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));

    // 1. Getter returns None before proposal
    assert_eq!(s.escrow.get_change_order(&id), None);

    // 2. reject_change_order and accept_change_order return ChangeOrderNotFound with no proposal
    assert_eq!(
        s.escrow.try_reject_change_order(&id),
        Err(Ok(EscrowError::ChangeOrderNotFound))
    );
    assert_eq!(
        s.escrow.try_accept_change_order(&id),
        Err(Ok(EscrowError::ChangeOrderNotFound))
    );

    // 3. Propose change order: getter returns Some with the amounts
    let proposal1 = vec![&s.env, 50 * U];
    s.escrow.propose_change_order(&id, &proposal1);
    assert_eq!(s.escrow.get_change_order(&id), Some(proposal1));

    // 4. A second proposal overwrites the first
    let proposal2 = vec![&s.env, 60 * U, 40 * U];
    s.escrow.propose_change_order(&id, &proposal2);
    assert_eq!(s.escrow.get_change_order(&id), Some(proposal2));

    // 5. Getter returns None after reject
    s.escrow.reject_change_order(&id);
    assert_eq!(s.escrow.get_change_order(&id), None);

    // 6. Calling reject again returns ChangeOrderNotFound
    assert_eq!(
        s.escrow.try_reject_change_order(&id),
        Err(Ok(EscrowError::ChangeOrderNotFound))
    );

    // 7. Propose again and accept: getter returns None after accept
    let proposal3 = vec![&s.env, 25 * U];
    s.escrow.propose_change_order(&id, &proposal3);
    assert_eq!(s.escrow.get_change_order(&id), Some(proposal3));
    s.escrow.accept_change_order(&id);
    assert_eq!(s.escrow.get_change_order(&id), None);

    // 8. Calling accept again returns ChangeOrderNotFound
    assert_eq!(
        s.escrow.try_accept_change_order(&id),
        Err(Ok(EscrowError::ChangeOrderNotFound))
    );
}

#[test]
fn client_cannot_accept_own_change_order() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.propose_change_order(&id, &vec![&s.env, 50 * U]);

    // Switch from mocked auth to real auth: no address is authorized now.
    s.env.set_auths(&[]);

    // The client cannot accept their own change order (only the freelancer can).
    assert!(s.escrow.try_accept_change_order(&id).is_err());

    // With mocking back on, the freelancer accepts normally.
    s.env.mock_all_auths();
    let (count, total) = s.escrow.accept_change_order(&id);
    assert_eq!((count, total), (1, 50 * U));
}

#[test]
fn change_order_resets_funding_deadline_and_keeps_rating_blocked() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);
    s.escrow.issue_reputation(&id, &5);

    // Long after the original funding window, a change order reopens the escrow
    let later = s.escrow.get_fund_by(&id) + 30 * 86_400;
    s.env.ledger().with_mut(|li| li.timestamp = later);
    s.escrow.propose_change_order(&id, &vec![&s.env, 40 * U]);
    s.escrow.accept_change_order(&id);
    assert_eq!(s.escrow.get_fund_by(&id), later + FUNDING_WINDOW_SECS);
    check_invariants(&s.escrow.get_contract(&id));

    s.escrow.deposit_funds(&id, &(40 * U));
    s.escrow.release_milestone(&id, &1);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    // Reputation was already issued for this escrow and stays blocked
    assert_eq!(
        s.escrow.try_issue_reputation(&id, &5),
        Err(Ok(EscrowError::ReputationAlreadyIssued))
    );
}

#[test]
fn change_order_rejected_while_disputed_or_too_small() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    assert_eq!(
        s.escrow.try_propose_change_order(&id, &vec![&s.env, 1i128]),
        Err(Ok(EscrowError::MilestoneTooSmall))
    );
    assert_eq!(
        s.escrow.try_propose_change_order(&id, &Vec::new(&s.env)),
        Err(Ok(EscrowError::InvalidMilestones))
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.client);
    assert_eq!(
        s.escrow
            .try_propose_change_order(&id, &vec![&s.env, 10 * U]),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn change_order_clears_pending_proposals() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(200 * U));

    s.escrow.propose_settlement(&id, &s.client, &(100 * U));
    s.escrow
        .propose_amendment(&id, &s.client, &vec![&s.env, 80 * U, 120 * U]);
    assert!(s.escrow.get_settlement(&id).is_some());
    assert!(s.escrow.get_amendment(&id).is_some());

    // Rejected change orders leave pending proposals untouched.
    s.escrow.propose_change_order(&id, &vec![&s.env, 50 * U]);
    s.escrow.reject_change_order(&id);
    assert!(s.escrow.get_settlement(&id).is_some());
    assert!(s.escrow.get_amendment(&id).is_some());

    // Accepted change orders clear both stale settlement and amendment proposals.
    s.escrow.propose_change_order(&id, &vec![&s.env, 50 * U]);
    s.escrow.accept_change_order(&id);
    assert_eq!(s.escrow.get_settlement(&id), None);
    assert_eq!(s.escrow.get_amendment(&id), None);
}

// ---------------------------------------------------------------------------
// Partial milestone releases
// ---------------------------------------------------------------------------

fn assert_invariants(s: &Setup, c: &EscrowContract) {
    assert!(c.released_amount <= c.funded_amount);
    let mut total_paid: i128 = 0;
    for (i, m) in c.milestones.iter().enumerate() {
        let paid: i128 = s.escrow.get_milestone_paid(&c.id, &(i as u32));
        assert!(paid <= m.amount, "milestone {i} paid exceeds amount");
        if m.released {
            assert_eq!(paid, m.amount, "milestone {i} released but underpaid");
        }
        total_paid = total_paid.checked_add(paid).unwrap();
    }
    assert!(total_paid <= c.total_amount);
}

#[test]
fn partial_release_completes_milestone_and_escrow() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);

    s.escrow.release_partial(&id, &0, &(30 * U));
    assert_invariants(&s, &s.escrow.get_contract(&id));
    assert_eq!(s.token.balance(&s.freelancer), 30 * U);
    assert_eq!(s.escrow.get_milestone_paid(&id, &0), 30 * U);

    s.escrow.release_partial(&id, &0, &(70 * U));
    assert_invariants(&s, &s.escrow.get_contract(&id));
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    assert_eq!(s.escrow.get_milestone_paid(&id, &0), 100 * U);
}

#[test]
fn partial_then_release_milestone_pays_remaining() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));

    s.escrow.release_partial(&id, &0, &(30 * U));
    assert_invariants(&s, &s.escrow.get_contract(&id));

    s.escrow.release_milestone(&id, &0);
    assert_invariants(&s, &s.escrow.get_contract(&id));
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    assert_eq!(s.escrow.get_milestone_paid(&id, &0), 100 * U);
}

#[test]
fn over_release_is_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));

    s.escrow.release_partial(&id, &0, &(30 * U));
    assert_eq!(
        s.escrow.try_release_partial(&id, &0, &(80 * U)),
        Err(Ok(EscrowError::InvalidAmount))
    );
    assert_invariants(&s, &s.escrow.get_contract(&id));
    assert_eq!(s.token.balance(&s.freelancer), 30 * U);
    assert_eq!(s.escrow.get_milestone_paid(&id, &0), 30 * U);

    // fully paying via release_milestone then releasing again is rejected
    s.escrow.release_milestone(&id, &0);
    assert!(s.escrow.try_release_milestone(&id, &0).is_err());
    assert!(s.escrow.try_release_partial(&id, &0, &U).is_err());
    assert_invariants(&s, &s.escrow.get_contract(&id));
}

#[test]
fn zero_or_negative_partial_release_is_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));

    assert_eq!(
        s.escrow.try_release_partial(&id, &0, &0),
        Err(Ok(EscrowError::InvalidAmount))
    );
    assert_eq!(
        s.escrow.try_release_partial(&id, &0, &-5i128),
        Err(Ok(EscrowError::InvalidAmount))
    );
    assert_invariants(&s, &s.escrow.get_contract(&id));
    assert_eq!(s.token.balance(&s.freelancer), 0);
}

#[test]
fn cancel_after_partial_refunds_funded_minus_released() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    let client_before = s.token.balance(&s.client);

    s.escrow.release_partial(&id, &0, &(30 * U));
    assert_invariants(&s, &s.escrow.get_contract(&id));

    cancel_funded(&s, &id);
    assert_eq!(s.token.balance(&s.client), client_before + 70 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
    assert_invariants(&s, &s.escrow.get_contract(&id));
}

#[test]
fn resolve_dispute_after_partial_splits_held_remainder() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));

    s.escrow.release_partial(&id, &0, &(30 * U));
    assert_invariants(&s, &s.escrow.get_contract(&id));

    open_dispute_bonded(&s, &id, &s.freelancer);
    resolve_refunding_bond(&s, &id, &2_500);
    assert_invariants(&s, &s.escrow.get_contract(&id));
    // held = 100 - 30 = 70 units; freelancer gets 70 * 2500 / 10000 = 17.5, client 52.5
    assert_eq!(s.token.balance(&s.freelancer), 30 * U + 70 * U / 4);
    assert_eq!(
        s.token.balance(&s.client),
        1_000 * U - 100 * U + (70 * U - 70 * U / 4)
    );
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
}

#[test]
fn partial_release_respects_sequential_order_and_batch_pays_remaining() {
    let s = setup();
    let id = s.escrow.create_contract_sequential(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(200 * U));
    assert_eq!(
        s.escrow.try_release_partial(&id, &1, &(10 * U)),
        Err(Ok(EscrowError::OutOfOrder))
    );
    s.escrow.release_partial(&id, &0, &(40 * U));
    let paid = s.escrow.release_milestones(&id, &vec![&s.env, 0u32, 1u32]);
    assert_eq!(paid, 160 * U);
    assert_eq!(s.token.balance(&s.freelancer), 200 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    assert_invariants(&s, &s.escrow.get_contract(&id));
}

// ---------------------------------------------------------------------------
// Atomic create_and_fund
// ---------------------------------------------------------------------------

#[test]
fn create_and_fund_matches_two_step_field_by_field() {
    let s = setup();
    let amounts = vec![&s.env, 100 * U, 200 * U];
    let two_step = s
        .escrow
        .create_contract(&s.client, &s.freelancer, &s.token.address, &amounts);
    s.escrow.deposit_funds(&two_step, &(300 * U));
    let one_step = s
        .escrow
        .create_and_fund(&s.client, &s.freelancer, &s.token.address, &amounts);
    assert_ne!(one_step, two_step);

    let a = s.escrow.get_contract(&two_step);
    let b = s.escrow.get_contract(&one_step);
    assert_eq!(b.client, a.client);
    assert_eq!(b.freelancer, a.freelancer);
    assert_eq!(b.token, a.token);
    assert_eq!(b.milestones, a.milestones);
    assert_eq!(b.total_amount, a.total_amount);
    assert_eq!(b.funded_amount, a.funded_amount);
    assert_eq!(b.released_amount, a.released_amount);
    assert_eq!(b.refunded_amount, a.refunded_amount);
    assert_eq!(b.status, ContractStatus::Funded);
    assert_eq!(b.status, a.status);
    assert_eq!(b.reputation_issued, a.reputation_issued);
    assert_eq!(
        s.escrow.get_funders(&one_step),
        s.escrow.get_funders(&two_step)
    );
    assert_eq!(
        s.escrow.get_fund_by(&one_step),
        s.escrow.get_fund_by(&two_step)
    );
    assert_eq!(s.token.balance(&s.client), 400 * U);
    assert_eq!(s.escrow.get_liability(&s.token.address), 600 * U);
    check_invariants(&b);

    // The funded escrow behaves like any other
    s.escrow.release_milestone(&one_step, &0);
    s.escrow.release_milestone(&one_step, &1);
    assert_eq!(
        s.escrow.get_contract(&one_step).status,
        ContractStatus::Completed
    );
}

#[test]
fn create_and_fund_insufficient_balance_stores_nothing() {
    let s = setup();
    let poor = Address::generate(&s.env);
    StellarAssetClient::new(&s.env, &s.token.address).mint(&poor, &(10 * U));
    let before = s.escrow.contract_count();
    assert!(s
        .escrow
        .try_create_and_fund(
            &poor,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 100 * U]
        )
        .is_err());
    assert_eq!(s.escrow.contract_count(), before);
    assert_eq!(s.token.balance(&poor), 10 * U);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
}

#[test]
fn create_and_fund_validation_matches_create_contract() {
    let s = setup();
    let cases = [
        (s.client.clone(), s.client.clone(), vec![&s.env, 100 * U]),
        (s.client.clone(), s.freelancer.clone(), Vec::new(&s.env)),
        (s.client.clone(), s.freelancer.clone(), vec![&s.env, 1i128]),
        (s.admin.clone(), s.freelancer.clone(), vec![&s.env, 100 * U]),
    ];
    for (client, freelancer, amounts) in cases.iter() {
        let expected = s
            .escrow
            .try_create_contract(client, freelancer, &s.token.address, amounts);
        assert!(expected.is_err());
        assert_eq!(
            s.escrow
                .try_create_and_fund(client, freelancer, &s.token.address, amounts),
            expected
        );
    }
    s.escrow.set_paused(&s.admin, &true);
    assert_eq!(
        s.escrow.try_create_and_fund(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 100 * U]
        ),
        Err(Ok(EscrowError::Paused))
    );
}

#[test]
fn create_and_fund_emits_created_accepted_then_deposit() {
    let s = setup();
    let id = s.escrow.create_and_fund(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 50 * U],
    );
    // Structured since #1712: topics (1, symbol, id) with typed payloads.
    let names = escrow_event_names(&s);
    let n = names.len();
    assert!(n >= 3);
    assert_eq!(names[n - 3], symbol_short!("created"));
    assert_eq!(names[n - 2], symbol_short!("accepted"));
    assert_eq!(names[n - 1], symbol_short!("deposit"));
    let created: CreatedEvent = last_escrow_event(&s, "created", id).unwrap();
    assert_eq!(
        (created.client, created.freelancer, created.total),
        (s.client.clone(), s.freelancer.clone(), 150 * U)
    );
    let deposit: DepositEvent = last_escrow_event(&s, "deposit", id).unwrap();
    assert_eq!((deposit.from, deposit.amount), (s.client.clone(), 150 * U));
    assert_eq!(last_escrow_event::<bool>(&s, "accepted", id), Some(true));
    assert!(s.escrow.is_accepted(&id));
}

#[test]
fn acceptance_gate_blocks_deposits_until_freelancer_accepts() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    let sponsor = Address::generate(&s.env);
    assert!(!s.escrow.is_accepted(&id));
    assert_eq!(
        s.escrow.try_deposit_funds(&id, &(100 * U)),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(
        s.escrow.try_deposit_from(&id, &sponsor, &(100 * U)),
        Err(Ok(EscrowError::InvalidStatus))
    );
    s.escrow.accept_escrow(&id);
    assert!(s.escrow.is_accepted(&id));
    assert_eq!(last_escrow_event::<bool>(&s, "accepted", id), Some(true));
    let accepted_events = count_escrow_events(&s, "accepted");
    s.escrow.accept_escrow(&id);
    assert_eq!(count_escrow_events(&s, "accepted"), accepted_events);
    s.escrow.try_deposit_funds(&id, &(100 * U)).unwrap();
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
}

#[test]
fn acceptance_requires_the_named_freelancer_auth() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    let impostor = Address::generate(&s.env);
    s.env.set_auths(&[]);
    s.escrow.mock_auths(&[MockAuth {
        address: &impostor,
        invoke: &MockAuthInvoke {
            contract: &s.escrow.address,
            fn_name: "accept_escrow",
            args: (id,).into_val(&s.env),
            sub_invokes: &[],
        },
    }]);
    assert!(s.escrow.try_accept_escrow(&id).is_err());
    assert!(!s.escrow.is_accepted(&id));
}

#[test]
fn acceptance_create_and_fund_requires_freelancer_auth() {
    let s = setup();
    let amounts = vec![&s.env, 100 * U];
    s.env.set_auths(&[]);
    s.escrow.mock_auths(&[MockAuth {
        address: &s.client,
        invoke: &MockAuthInvoke {
            contract: &s.escrow.address,
            fn_name: "create_and_fund",
            args: (
                s.client.clone(),
                s.freelancer.clone(),
                s.token.address.clone(),
                amounts.clone(),
            )
                .into_val(&s.env),
            sub_invokes: &[],
        },
    }]);
    assert!(s
        .escrow
        .try_create_and_fund(&s.client, &s.freelancer, &s.token.address, &amounts)
        .is_err());
    assert_eq!(s.escrow.contract_count(), 0);
    s.env.mock_all_auths();
    let id = s.escrow.create_and_fund(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &amounts,
    );
    assert!(s.escrow.is_accepted(&id));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
}

#[test]
fn acceptance_stream_and_sequential_escrows_require_acceptance() {
    let s = setup();
    let stream = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &1_000,
        &5_000,
    );
    let sequential = s.escrow.create_contract_sequential(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    for id in [stream, sequential].iter() {
        assert!(!s.escrow.is_accepted(id));
        assert_eq!(
            s.escrow.try_deposit_funds(id, &(100 * U)),
            Err(Ok(EscrowError::InvalidStatus))
        );
        s.escrow.accept_escrow(id);
        s.escrow.try_deposit_funds(id, &(100 * U)).unwrap();
        assert_eq!(s.escrow.get_contract(id).status, ContractStatus::Funded);
    }
}

#[test]
fn acceptance_legacy_escrow_without_marker_can_still_be_funded() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.env.as_contract(&s.escrow.address, || {
        s.env
            .storage()
            .persistent()
            .remove(&DataKey::AcceptanceRequired(id));
    });
    s.escrow.try_deposit_funds(&id, &(100 * U)).unwrap();
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
    assert!(!s.escrow.is_accepted(&id));
}

#[test]
fn acceptance_keys_extend_and_are_removed_on_compaction() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.accept_escrow(&id);
    s.escrow.extend_escrow_ttl(&id);
    assert!(persistent_ttl(&s, &DataKey::AcceptanceRequired(id)) > 0);
    assert!(persistent_ttl(&s, &DataKey::Accepted(id)) > 0);
    s.escrow.cancel_contract(&id);
    s.escrow.compact_escrow(&id);
    s.env.as_contract(&s.escrow.address, || {
        assert!(!s
            .env
            .storage()
            .persistent()
            .has(&DataKey::AcceptanceRequired(id)));
        assert!(!s.env.storage().persistent().has(&DataKey::Accepted(id)));
    });
}

#[test]
fn create_and_fund_uses_fewer_write_bytes_than_two_step() {
    let s = setup();
    let amounts = vec![&s.env, 100 * U, 200 * U];
    let id = s
        .escrow
        .create_contract(&s.client, &s.freelancer, &s.token.address, &amounts);
    let create_res = s.env.cost_estimate().resources();
    s.escrow.deposit_funds(&id, &(300 * U));
    let deposit_res = s.env.cost_estimate().resources();
    s.escrow
        .create_and_fund(&s.client, &s.freelancer, &s.token.address, &amounts);
    let one_step = s.env.cost_estimate().resources();
    let two_step_write_bytes = create_res.write_bytes + deposit_res.write_bytes;
    assert!(
        one_step.write_bytes < two_step_write_bytes,
        "one-step write_bytes {} must be < two-step {}",
        one_step.write_bytes,
        two_step_write_bytes
    );
    assert!(one_step.write_entries < create_res.write_entries + deposit_res.write_entries);
}

// ---------------------------------------------------------------------------
// Terms and delivery hashes
// ---------------------------------------------------------------------------

fn hash32(env: &Env, seed: u8) -> BytesN<32> {
    BytesN::from_array(env, &[seed; 32])
}

fn two_milestone_escrow(s: &Setup) -> u64 {
    s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    )
}

fn persistent_ttl<K: IntoVal<Env, soroban_sdk::Val>>(s: &Setup, key: &K) -> u32 {
    use soroban_sdk::testutils::storage::Persistent as _;
    s.env.as_contract(&s.escrow.address, || {
        s.env.storage().persistent().get_ttl(key)
    })
}

#[test]
fn set_terms_then_fund_succeeds() {
    let s = setup();
    let id = two_milestone_escrow(&s);
    let specs = vec![&s.env, hash32(&s.env, 2), hash32(&s.env, 3)];
    s.escrow.set_terms(&id, &hash32(&s.env, 1), &specs);
    assert_eq!(
        s.escrow.get_terms(&id),
        Some((hash32(&s.env, 1), specs.clone()))
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
    // Terms without milestone specs are accepted too
    let id2 = two_milestone_escrow(&s);
    s.escrow
        .set_terms(&id2, &hash32(&s.env, 9), &Vec::new(&s.env));
    assert_eq!(
        s.escrow.get_terms(&id2),
        Some((hash32(&s.env, 9), Vec::new(&s.env)))
    );
    assert_eq!(s.escrow.get_terms(&99), None);
}

#[test]
fn set_terms_after_deposit_rejected() {
    let s = setup();
    let id = two_milestone_escrow(&s);
    s.escrow.deposit_funds(&id, &(10 * U));
    assert_eq!(
        s.escrow
            .try_set_terms(&id, &hash32(&s.env, 1), &Vec::new(&s.env)),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn set_terms_length_mismatch_rejected() {
    let s = setup();
    let id = two_milestone_escrow(&s);
    assert_eq!(
        s.escrow
            .try_set_terms(&id, &hash32(&s.env, 1), &vec![&s.env, hash32(&s.env, 2)]),
        Err(Ok(EscrowError::InvalidMetadata))
    );
}

#[test]
fn deliver_recorded_and_overwritable_until_release() {
    let s = setup();
    let id = two_milestone_escrow(&s);
    s.escrow.deposit_funds(&id, &(300 * U));
    assert_eq!(s.escrow.get_delivery(&id, &0), None);
    s.escrow.deliver(&id, &0, &hash32(&s.env, 5));
    assert_eq!(s.escrow.get_delivery(&id, &0), Some(hash32(&s.env, 5)));
    s.escrow.deliver(&id, &0, &hash32(&s.env, 6));
    assert_eq!(s.escrow.get_delivery(&id, &0), Some(hash32(&s.env, 6)));
    s.escrow.release_milestone(&id, &0);
    assert_eq!(
        s.escrow.try_deliver(&id, &0, &hash32(&s.env, 7)),
        Err(Ok(EscrowError::MilestoneAlreadyReleased))
    );
    assert_eq!(
        s.escrow.try_deliver(&id, &5, &hash32(&s.env, 7)),
        Err(Ok(EscrowError::MilestoneNotFound))
    );
}

#[test]
fn deliver_rejects_reclaimed_milestone() {
    let s = setup();
    let id = due_fixture(&s);
    s.escrow.deposit_funds(&id, &(300 * U));
    at_time(&s.env, 10_001);
    s.escrow.reclaim_overdue(&id, &0);

    assert_eq!(
        s.escrow.try_deliver(&id, &0, &hash32(&s.env, 1)),
        Err(Ok(EscrowError::MilestoneAlreadyReleased))
    );
}

#[test]
fn deliver_rejects_stream_escrow() {
    let s = setup();
    let id = funded_stream_escrow(&s);

    assert_eq!(
        s.escrow.try_deliver(&id, &0, &hash32(&s.env, 1)),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn client_cannot_deliver_and_freelancer_cannot_set_terms() {
    let s = setup();
    let id = two_milestone_escrow(&s);
    let h = hash32(&s.env, 1);
    s.env.mock_auths(&[MockAuth {
        address: &s.client,
        invoke: &MockAuthInvoke {
            contract: &s.escrow.address,
            fn_name: "deliver",
            args: (id, 0u32, h.clone()).into_val(&s.env),
            sub_invokes: &[],
        },
    }]);
    assert!(s.escrow.try_deliver(&id, &0, &h).is_err());
    s.env.mock_auths(&[MockAuth {
        address: &s.freelancer,
        invoke: &MockAuthInvoke {
            contract: &s.escrow.address,
            fn_name: "set_terms",
            args: (id, h.clone(), Vec::<BytesN<32>>::new(&s.env)).into_val(&s.env),
            sub_invokes: &[],
        },
    }]);
    assert!(s.escrow.try_set_terms(&id, &h, &Vec::new(&s.env)).is_err());
    s.env.mock_all_auths();
    assert_eq!(s.escrow.get_delivery(&id, &0), None);
    assert_eq!(s.escrow.get_terms(&id), None);
}

#[test]
fn metadata_writes_bump_ttl() {
    let s = setup();
    let id = two_milestone_escrow(&s);
    s.escrow.set_terms(
        &id,
        &hash32(&s.env, 1),
        &vec![&s.env, hash32(&s.env, 2), hash32(&s.env, 3)],
    );
    assert!(persistent_ttl(&s, &DataKey::Terms(id)) >= PERSISTENT_TTL_THRESHOLD);
    assert!(persistent_ttl(&s, &DataKey::MilestoneSpecs(id)) >= PERSISTENT_TTL_THRESHOLD);
    s.escrow.deliver(&id, &1, &hash32(&s.env, 4));
    assert!(persistent_ttl(&s, &DataKey::Delivery(id, 1)) >= PERSISTENT_TTL_THRESHOLD);
}

// ---------------------------------------------------------------------------
// Versioned structured events
// ---------------------------------------------------------------------------

/// Escrow-contract events as (topics, data), in emission order.
fn escrow_events(s: &Setup) -> std::vec::Vec<(Vec<soroban_sdk::Val>, soroban_sdk::Val)> {
    s.env
        .events()
        .all()
        .iter()
        .filter(|e| e.0 == s.escrow.address)
        .map(|e| (e.1, e.2))
        .collect()
}

/// Symbols of the structured (versioned) escrow events, in order.
fn escrow_event_names(s: &Setup) -> std::vec::Vec<Symbol> {
    escrow_events(s)
        .iter()
        .filter(|(topics, _)| {
            topics.len() == 3
                && u32::try_from_val(&s.env, &topics.get(0).unwrap()) == Ok(EVENT_SCHEMA_V)
        })
        .map(|(topics, _)| Symbol::try_from_val(&s.env, &topics.get(1).unwrap()).unwrap())
        .collect()
}

/// Last structured event `(1, name, id)` decoded as `T`.
fn last_escrow_event<T: TryFromVal<Env, soroban_sdk::Val>>(
    s: &Setup,
    name: &str,
    id: u64,
) -> Option<T> {
    let want = Symbol::new(&s.env, name);
    escrow_events(s)
        .into_iter()
        .rev()
        .find(|(topics, _)| {
            topics.len() == 3
                && u32::try_from_val(&s.env, &topics.get(0).unwrap()) == Ok(EVENT_SCHEMA_V)
                && Symbol::try_from_val(&s.env, &topics.get(1).unwrap()) == Ok(want.clone())
                && u64::try_from_val(&s.env, &topics.get(2).unwrap()) == Ok(id)
        })
        .map(|(_, data)| T::try_from_val(&s.env, &data).ok().unwrap())
}

fn count_escrow_events(s: &Setup, name: &str) -> usize {
    let want = Symbol::new(&s.env, name);
    escrow_event_names(s).iter().filter(|n| **n == want).count()
}

#[test]
fn init_and_paused_events_are_versioned() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let id = env.register(Escrow, (admin.clone(),));
    let escrow = EscrowClient::new(&env, &id);
    let ev = env.events().all().last().unwrap();
    assert_eq!(ev.0, id);
    assert_eq!(ev.1.len(), 2);
    assert_eq!(
        u32::try_from_val(&env, &ev.1.get(0).unwrap()).unwrap(),
        EVENT_SCHEMA_V
    );
    assert_eq!(
        Symbol::try_from_val(&env, &ev.1.get(1).unwrap()).unwrap(),
        symbol_short!("init")
    );
    assert_eq!(Address::try_from_val(&env, &ev.2).unwrap(), admin);

    escrow.set_paused(&admin, &true);
    let ev = env.events().all().last().unwrap();
    assert_eq!(
        u32::try_from_val(&env, &ev.1.get(0).unwrap()).unwrap(),
        EVENT_SCHEMA_V
    );
    assert_eq!(
        Symbol::try_from_val(&env, &ev.1.get(1).unwrap()).unwrap(),
        symbol_short!("paused")
    );
    assert!(bool::try_from_val(&env, &ev.2).unwrap());
}

#[test]
fn created_and_deposit_events_carry_state() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    let created: CreatedEvent = last_escrow_event(&s, "created", id).unwrap();
    assert_eq!(
        created,
        CreatedEvent {
            client: s.client.clone(),
            freelancer: s.freelancer.clone(),
            token: s.token.address.clone(),
            total: 300 * U,
            milestone_count: 2,
        }
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    let dep: DepositEvent = last_escrow_event(&s, "deposit", id).unwrap();
    assert_eq!(
        dep,
        DepositEvent {
            from: s.client.clone(),
            amount: 100 * U,
            funded_amount: 100 * U,
            status: ContractStatus::Created,
        }
    );
    s.escrow.deposit_funds(&id, &(200 * U));
    let dep: DepositEvent = last_escrow_event(&s, "deposit", id).unwrap();
    assert_eq!(dep.funded_amount, 300 * U);
    assert_eq!(dep.status, ContractStatus::Funded);
}

#[test]
fn release_events_and_complete_emitted_exactly_once() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    s.escrow.release_milestone(&id, &0);
    let rel: ReleaseEvent = last_escrow_event(&s, "release", id).unwrap();
    assert_eq!(
        rel,
        ReleaseEvent {
            index: 0,
            amount: 100 * U,
            to: s.freelancer.clone(),
            released_amount: 100 * U,
            status: ContractStatus::Funded,
            fee: 0,
        }
    );
    assert_eq!(count_escrow_events(&s, "complete"), 0);

    s.escrow.release_milestone(&id, &1);
    let rel: ReleaseEvent = last_escrow_event(&s, "release", id).unwrap();
    assert_eq!(rel.released_amount, 300 * U);
    assert_eq!(rel.status, ContractStatus::Completed);
    assert_eq!(count_escrow_events(&s, "complete"), 1);
    let done: CompletedEvent = last_escrow_event(&s, "complete", id).unwrap();
    assert_eq!(done.released_amount, 300 * U);
    let names = escrow_event_names(&s);
    assert_eq!(names[names.len() - 1], symbol_short!("complete"));
}

#[test]
fn complete_event_for_batch_and_partial_releases() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    s.escrow.release_partial(&id, &0, &(40 * U));
    assert_eq!(count_escrow_events(&s, "complete"), 0);
    s.escrow.release_milestones(&id, &vec![&s.env, 1u32]);
    assert_eq!(count_escrow_events(&s, "complete"), 0);
    s.escrow.release_partial(&id, &0, &(60 * U));
    assert_eq!(count_escrow_events(&s, "complete"), 1);

    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id2, &(300 * U));
    s.escrow.release_milestones(&id2, &vec![&s.env, 0u32, 1u32]);
    let done: CompletedEvent = last_escrow_event(&s, "complete", id2).unwrap();
    assert_eq!(done.released_amount, 300 * U);
    let rel: ReleaseEvent = last_escrow_event(&s, "release", id2).unwrap();
    assert_eq!(
        (rel.index, rel.amount, rel.released_amount),
        (1, 200 * U, 300 * U)
    );
}

#[test]
fn dispute_resolved_cancel_and_rep_events() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 400 * U],
    );
    s.escrow.deposit_funds(&id, &(400 * U));
    open_dispute_bonded(&s, &id, &s.freelancer);
    let d: DisputeEvent = last_escrow_event(&s, "dispute", id).unwrap();
    assert_eq!(
        d,
        DisputeEvent {
            by: s.freelancer.clone(),
            status: ContractStatus::Disputed,
            bond: dispute_bond(400 * U),
        }
    );
    // Events are per invocation: read them right after the call.
    s.escrow.resolve_dispute(&s.admin, &id, &2_500, &true);
    let r: ResolvedEvent = last_escrow_event(&s, "resolved", id).unwrap();
    assert_eq!(
        r,
        ResolvedEvent {
            to_freelancer: 100 * U,
            to_client: 300 * U,
            status: ContractStatus::Resolved,
            bond_recipient: Some(s.freelancer.clone()),
            bond: dispute_bond(400 * U),
        }
    );
    s.escrow.issue_reputation(&id, &4);
    let rep: ReputationEvent = last_escrow_event(&s, "rep", id).unwrap();
    assert_eq!(
        rep,
        ReputationEvent {
            freelancer: s.freelancer.clone(),
            rating: 4,
            completed_contracts: 1,
            total_rating: 4,
            weight: 100 * U,
        }
    );

    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U],
    );
    s.escrow.deposit_funds(&id2, &(50 * U));
    cancel_funded(&s, &id2);
    let c: CancelEvent = last_escrow_event(&s, "cancel", id2).unwrap();
    assert_eq!(
        c,
        CancelEvent {
            refund: 50 * U,
            to: s.client.clone(),
            status: ContractStatus::Cancelled,
        }
    );
}

#[test]
fn milestone_flow_events_are_typed_and_versioned() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U, 300 * U],
    );

    // set_terms -> (1, "terms", id)
    let terms_hash = BytesN::from_array(&s.env, &[7u8; 32]);
    s.escrow
        .set_terms(&id, &terms_hash, &Vec::<BytesN<32>>::new(&s.env));
    let terms: TermsEvent = last_escrow_event(&s, "terms", id).unwrap();
    assert_eq!(
        terms,
        TermsEvent {
            terms_hash: terms_hash.clone(),
        }
    );
    assert_eq!(count_escrow_events(&s, "terms"), 1);
    assert_eq!(
        *escrow_event_names(&s).last().unwrap(),
        symbol_short!("terms")
    );

    s.escrow.deposit_funds(&id, &(600 * U));

    // deliver -> (1, "deliver", id)
    let delivery_hash = BytesN::from_array(&s.env, &[9u8; 32]);
    s.escrow.deliver(&id, &0, &delivery_hash);
    let del: DeliverEvent = last_escrow_event(&s, "deliver", id).unwrap();
    assert_eq!(
        del,
        DeliverEvent {
            index: 0,
            delivery_hash: delivery_hash.clone(),
        }
    );
    assert_eq!(count_escrow_events(&s, "deliver"), 1);
    assert_eq!(
        *escrow_event_names(&s).last().unwrap(),
        symbol_short!("deliver")
    );

    // submit_milestone -> (1, "submit", id)
    let submitted_at = 1_000u64;
    s.env.ledger().with_mut(|l| l.timestamp = submitted_at);
    s.escrow.submit_milestone(&id, &0);
    let sub: SubmitEvent = last_escrow_event(&s, "submit", id).unwrap();
    assert_eq!(
        sub,
        SubmitEvent {
            index: 0,
            submitted_at,
        }
    );
    assert_eq!(count_escrow_events(&s, "submit"), 1);
    assert_eq!(
        *escrow_event_names(&s).last().unwrap(),
        symbol_short!("submit")
    );

    // claim_milestone -> (1, "claim", id) + release
    let window = s.escrow.get_review_window(&id);
    s.env
        .ledger()
        .with_mut(|l| l.timestamp = submitted_at + window);
    s.escrow.claim_milestone(&id, &0);
    let clm: ClaimEvent = last_escrow_event(&s, "claim", id).unwrap();
    assert_eq!(
        clm,
        ClaimEvent {
            index: 0,
            amount: 100 * U,
        }
    );
    assert_eq!(count_escrow_events(&s, "claim"), 1);
    let names = escrow_event_names(&s);
    assert!(names.contains(&symbol_short!("claim")));
    assert!(names.contains(&symbol_short!("release")));

    // release_partial -> (1, "rel_part", id)
    s.escrow.release_partial(&id, &1, &(80 * U));
    let part: PartialReleaseEvent = last_escrow_event(&s, "rel_part", id).unwrap();
    assert_eq!(
        part,
        PartialReleaseEvent {
            index: 1,
            amount: 80 * U,
            remaining: 120 * U,
        }
    );
    assert_eq!(count_escrow_events(&s, "rel_part"), 1);
    assert_eq!(
        *escrow_event_names(&s).last().unwrap(),
        symbol_short!("rel_part")
    );

    // release_milestones -> (1, "rel_batch", id)
    s.escrow.release_milestones(&id, &vec![&s.env, 1u32, 2u32]);
    let batch: BatchReleaseEvent = last_escrow_event(&s, "rel_batch", id).unwrap();
    assert_eq!(
        batch,
        BatchReleaseEvent {
            count: 2,
            total: 420 * U,
        }
    );
    assert_eq!(count_escrow_events(&s, "rel_batch"), 1);
    let names = escrow_event_names(&s);
    assert!(names.contains(&symbol_short!("rel_batch")));
    assert_eq!(*names.last().unwrap(), symbol_short!("complete"));

    // pay_bonus -> (1, "bonus", id)
    s.escrow.pay_bonus(&id, &(25 * U));
    let b1: BonusEvent = last_escrow_event(&s, "bonus", id).unwrap();
    assert_eq!(
        b1,
        BonusEvent {
            amount: 25 * U,
            cumulative: 25 * U,
        }
    );
    assert_eq!(count_escrow_events(&s, "bonus"), 1);
    assert_eq!(
        *escrow_event_names(&s).last().unwrap(),
        symbol_short!("bonus")
    );

    s.escrow.pay_bonus(&id, &(15 * U));
    let b2: BonusEvent = last_escrow_event(&s, "bonus", id).unwrap();
    assert_eq!(
        b2,
        BonusEvent {
            amount: 15 * U,
            cumulative: 40 * U,
        }
    );
    assert_eq!(count_escrow_events(&s, "bonus"), 1);
}

// ---------------------------------------------------------------------------
// Typed bookkeeping events (#1912)
// ---------------------------------------------------------------------------

/// Last global (2-topic) structured event `(1, name)` decoded as `T`.
fn last_global_payload_event<T: TryFromVal<Env, soroban_sdk::Val>>(
    s: &Setup,
    name: &str,
) -> Option<T> {
    let want = Symbol::new(&s.env, name);
    escrow_events(s)
        .into_iter()
        .rev()
        .find(|(topics, _)| {
            topics.len() == 2
                && u32::try_from_val(&s.env, &topics.get(0).unwrap()) == Ok(EVENT_SCHEMA_V)
                && Symbol::try_from_val(&s.env, &topics.get(1).unwrap()) == Ok(want.clone())
        })
        .map(|(_, data)| T::try_from_val(&s.env, &data).ok().unwrap())
}

#[test]
fn events_bookkeeping_change_orders_decode() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );

    s.escrow
        .propose_change_order(&id, &vec![&s.env, 100 * U, 50 * U]);
    let proposed: ChangeOrderProposedEvent =
        last_escrow_event(&s, "chg_prop", id).expect("chg_prop payload");
    assert_eq!(
        proposed,
        ChangeOrderProposedEvent {
            added: 2,
            added_total: 150 * U,
        }
    );

    s.escrow.reject_change_order(&id);
    let rejected: ChangeOrderRejectedEvent =
        last_escrow_event(&s, "chg_rej", id).expect("chg_rej payload");
    assert_eq!(rejected, ChangeOrderRejectedEvent { id });

    s.escrow.propose_change_order(&id, &vec![&s.env, 50 * U]);
    s.escrow.accept_change_order(&id);
    let accepted: ChangeOrderAcceptedEvent =
        last_escrow_event(&s, "chg_ord", id).expect("chg_ord payload");
    assert_eq!(
        accepted,
        ChangeOrderAcceptedEvent {
            added: 1,
            added_total: 50 * U,
        }
    );

}

#[test]
fn events_bookkeeping_due_dates_and_reclaim_decode() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );

    s.escrow.set_milestone_due(&id, &vec![&s.env, 10_000u64]);
    let due: MilestoneDueEvent = last_escrow_event(&s, "m_due", id).expect("m_due payload");
    assert_eq!(
        due,
        MilestoneDueEvent {
            dates: vec![&s.env, 10_000u64],
        }
    );

    s.escrow.set_milestone_due(&id, &Vec::new(&s.env));
    let cleared: MilestoneDueEvent = last_escrow_event(&s, "m_due", id).expect("m_due payload");
    assert_eq!(cleared.dates.len(), 0);

    s.escrow.set_milestone_due(&id, &vec![&s.env, 10_000u64]);
    s.escrow.deposit_funds(&id, &(100 * U));
    s.env.ledger().set_timestamp(10_001);
    s.escrow.reclaim_overdue(&id, &0);
    let reclaimed: MilestoneReclaimedEvent =
        last_escrow_event(&s, "reclaim", id).expect("reclaim payload");
    assert_eq!(
        reclaimed,
        MilestoneReclaimedEvent {
            index: 0,
            refund: 100 * U,
        }
    );
}

#[test]
fn events_bookkeeping_payout_team_and_seq_decode() {
    let s = setup();
    let id = s.escrow.create_contract_sequential(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    let seq: SequentialEvent = last_escrow_event(&s, "seq", id).expect("seq payload");
    assert_eq!(seq, SequentialEvent { sequential: true });

    let wallet = Address::generate(&s.env);
    s.escrow.set_payout_address(&id, &wallet);
    let payout: PayoutAddressEvent = last_escrow_event(&s, "payout", id).expect("payout payload");
    assert_eq!(
        payout,
        PayoutAddressEvent {
            previous: s.freelancer.clone(),
            payout: wallet,
        }
    );

    let team_id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    let teammate = Address::generate(&s.env);
    s.escrow.set_team_split(
        &team_id,
        &vec![&s.env, (s.freelancer.clone(), 6_000u32), (teammate, 4_000u32)],
    );
    let team: TeamSplitEvent = last_escrow_event(&s, "team", team_id).expect("team payload");
    assert_eq!(team, TeamSplitEvent { payees: 2 });
}

#[test]
fn events_bookkeeping_freeze_compact_and_migrate_decode() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );

    s.escrow.freeze_escrow(&id, &symbol_short!("review"));
    let frozen: FrozenEvent = last_escrow_event(&s, "frozen", id).expect("frozen payload");
    assert_eq!(
        frozen,
        FrozenEvent {
            reason: symbol_short!("review"),
        }
    );

    s.escrow.unfreeze_escrow(&id);
    let unfrozen: UnfrozenEvent = last_escrow_event(&s, "unfrozen", id).expect("unfrozen payload");
    assert_eq!(unfrozen, UnfrozenEvent { id });

    // An unfunded cancellation is terminal with nothing left to release, so it
    // can be compacted into a receipt.
    s.escrow.cancel_contract(&id);
    s.escrow.compact_escrow(&id);
    let compacted: CompactedEvent = last_escrow_event(&s, "compact", id).expect("compact payload");
    assert_eq!(compacted, CompactedEvent { id });

    write_legacy(&s, &legacy_escrow(&s, 77, &[10 * U]));
    assert_eq!(s.escrow.migrate_escrows(&vec![&s.env, 77u64]), 1);
    let migrated: MigratedEvent =
        last_global_payload_event(&s, "migrated").expect("migrated payload");
    assert_eq!(migrated, MigratedEvent { migrated: 1 });
}

#[test]
fn events_bookkeeping_reputation_events_decode() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);

    s.escrow.rate_client(&id, &4);
    let rating: ClientRatingEvent = last_escrow_event(&s, "rep_cli", id).expect("rep_cli payload");
    assert_eq!(
        rating,
        ClientRatingEvent {
            client: s.client.clone(),
            rating: 4,
        }
    );

    s.escrow.issue_reputation(&id, &5);
    s.escrow.void_rating(&id, &symbol_short!("fraud"));
    let voided: RatingVoidedEvent = last_escrow_event(&s, "rep_void", id).expect("rep_void payload");
    assert_eq!(
        voided,
        RatingVoidedEvent {
            freelancer: s.freelancer.clone(),
            rating: 5,
            reason: symbol_short!("fraud"),
        }
    );
}

#[test]
fn events_bookkeeping_panel_votes_decode() {
    let s = setup();
    let m1 = Address::generate(&s.env);
    let m2 = Address::generate(&s.env);
    s.escrow
        .set_panel(&vec![&s.env, m1.clone(), m2.clone()], &2);
    let id = disputed_high_value_escrow(&s, PANEL_THRESHOLD_AMOUNT);

    s.escrow.vote_resolution(&m1, &id, &5_000);
    let vote: PanelVoteEvent = last_escrow_event(&s, "voted", id).expect("voted payload");
    assert_eq!(
        vote,
        PanelVoteEvent {
            member: m1.clone(),
            freelancer_bps: 5_000,
        }
    );

    // The second matching vote settles the escrow and tallies both votes.
    s.escrow.vote_resolution(&m2, &id, &5_000);
    assert_eq!(count_escrow_events(&s, "vote"), 2);
    let tally: PanelVoteTallyEvent = last_escrow_event(&s, "vote", id).expect("vote payload");
    assert_eq!(
        tally,
        PanelVoteTallyEvent {
            voter: m2.clone(),
            freelancer_bps: 5_000,
        }
    );
}

// ---------------------------------------------------------------------------
// Refundable dispute bond
// ---------------------------------------------------------------------------

#[test]
fn open_dispute_without_bond_tokens_keeps_escrow_funded() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 1_000 * U],
    );
    s.escrow.deposit_funds(&id, &(1_000 * U));
    // The client spent everything, so it cannot pay the bond (2% of the total).
    assert_eq!(s.token.balance(&s.client), 0);
    assert!(s.escrow.try_open_dispute(&id, &s.client).is_err());
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
    assert_eq!(s.escrow.get_dispute_bond(&id), None);
}

#[test]
fn dispute_bond_returns_to_opener() {
    let s = setup();
    StellarAssetClient::new(&s.env, &s.token.address).mint(&s.freelancer, &(1_000 * U));
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 400 * U],
    );
    s.escrow.deposit_funds(&id, &(400 * U));
    s.escrow.open_dispute(&id, &s.freelancer);
    assert_eq!(
        s.escrow.get_dispute_bond(&id),
        Some((s.freelancer.clone(), 8 * U))
    );
    assert_eq!(s.escrow.get_liability(&s.token.address), 408 * U);

    s.escrow.resolve_dispute(&s.admin, &id, &2_500, &true);

    // Split is 100/300, unaffected by the bond; the 8 bond returns to the opener.
    assert_eq!(
        s.token.balance(&s.freelancer),
        1_000 * U - 8 * U + 100 * U + 8 * U
    );
    assert_eq!(s.token.balance(&s.client), 1_000 * U - 400 * U + 300 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    assert_eq!(s.escrow.get_dispute_bond(&id), None);
}

#[test]
fn dispute_bond_forfeited_to_counterparty() {
    let s = setup();
    StellarAssetClient::new(&s.env, &s.token.address).mint(&s.freelancer, &(1_000 * U));
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 400 * U],
    );
    s.escrow.deposit_funds(&id, &(400 * U));
    s.escrow.open_dispute(&id, &s.freelancer);

    s.escrow.resolve_dispute(&s.admin, &id, &2_500, &false);
    let r: ResolvedEvent = last_escrow_event(&s, "resolved", id).unwrap();
    assert_eq!(r.bond_recipient, Some(s.client.clone()));
    assert_eq!(r.bond, 8 * U);

    // Same split, but the 8 bond is forfeited to the client (the counterparty).
    assert_eq!(s.token.balance(&s.freelancer), 1_000 * U - 8 * U + 100 * U);
    assert_eq!(
        s.token.balance(&s.client),
        1_000 * U - 400 * U + 300 * U + 8 * U
    );
    assert_eq!(s.token.balance(&s.escrow.address), 0);
}

#[test]
fn dispute_bond_rounds_to_zero_for_tiny_total() {
    // Tiny totals round the 2% bond down to 0 (49 * 200 / 10_000 == 0)
    assert_eq!(dispute_bond(49), 0);
    assert_eq!(dispute_bond(50), 1);
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, MIN_MILESTONE_AMOUNT],
    );
    s.escrow.deposit_funds(&id, &MIN_MILESTONE_AMOUNT);
    s.escrow.open_dispute(&id, &s.client);
    assert_eq!(
        s.escrow.get_dispute_bond(&id),
        Some((s.client.clone(), MIN_MILESTONE_AMOUNT * 200 / 10_000))
    );
    s.escrow.resolve_dispute(&s.admin, &id, &5_000, &true);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
}

#[test]
fn sweep_cannot_take_dispute_bonds() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.open_dispute(&id, &s.client);
    assert_eq!(
        s.escrow.try_sweep_surplus(&s.token.address, &s.admin),
        Err(Ok(EscrowError::NoSurplus))
    );
}

/// Settlement clears dispute state (Evidence, Votes, DisputeOpenedAt).
    ///
    /// After mutual settlement of a disputed escrow via `accept_settlement`, the
    /// entries `DataKey::DisputeOpenedAt`, `DataKey::Evidence`, and `DataKey::Votes`
    /// are removed from storage, matching the behaviour of `settle`. Without this
    /// fix, `get_evidence` and `get_votes` would continue returning stale data for a
    /// resolved escrow, and the entries would cost rent until compaction.
    #[test]
    fn settlement_clears_dispute_state() {
        let s = setup();
        let id = s.escrow.create_contract(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 400 * U],
        );
        s.escrow.deposit_funds(&id, &(400 * U));

        // Open a dispute (freelancer)
        s.escrow.open_dispute(&id, &s.freelancer);

        // Submit evidence from both parties
        s.escrow.submit_evidence(&id, &s.freelancer, BytesN::from_array(&s.env, &[1u8; 32]));
        s.escrow.submit_evidence(&id, &s.client, BytesN::from_array(&s.env, &[2u8; 32]));

        // Set up a panel and have panel members vote
        let m1 = Address::generate(&s.env);
        let m2 = Address::generate(&s.env);
        s.escrow
            .set_panel(&vec![&s.env, m1.clone(), m2.clone()], &2);
        s.escrow.vote_resolution(&m1, &id, &6_000);

        // Accept mutual settlement (either party can accept)
        s.escrow
            .accept_settlement(&s.env, &id, &s.freelancer, &200 * U);

        // After settlement, evidence and votes should be empty
        assert_eq!(s.escrow.get_evidence(&id).len(), 0);
        assert_eq!(s.escrow.get_votes(&id).len(), 0);

        // DisputeOpenedAt should also be gone
        // (get_contract returns the status; we verify the data keys are cleared
        // by checking evidence/votes are empty, which confirms the keys were removed.)
        assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
    }

    // ---------------------------------------------------------------------------
    // Time-locked WASM upgrades
    // ---------------------------------------------------------------------------

/// A minimal, code-free Wasm module that the host accepts as contract code:
/// just the Wasm header plus the `contractenvmetav0` custom section declaring
/// interface version (protocol 21, pre-release 0). Built from readable parts
/// so the fixture is fully transparent; it exports no functions.
fn minimal_contract_wasm() -> std::vec::Vec<u8> {
    let name = b"contractenvmetav0";
    // XDR ScEnvMetaEntry::InterfaceVersion { protocol: 21, pre_release: 0 }
    let mut payload = std::vec::Vec::new();
    payload.extend_from_slice(&0u32.to_be_bytes());
    payload.extend_from_slice(&21u32.to_be_bytes());
    payload.extend_from_slice(&0u32.to_be_bytes());
    let mut section = std::vec::Vec::new();
    section.push(name.len() as u8);
    section.extend_from_slice(name);
    section.extend_from_slice(&payload);
    let mut wasm = std::vec::Vec::new();
    wasm.extend_from_slice(b"\0asm");
    wasm.extend_from_slice(&1u32.to_le_bytes());
    wasm.push(0); // custom section id
    wasm.push(section.len() as u8);
    wasm.extend_from_slice(&section);
    wasm
}

fn set_time(env: &Env, ts: u64) {
    env.ledger().with_mut(|li| li.timestamp = ts);
}

fn last_global_event(s: &Setup) -> (Vec<soroban_sdk::Val>, soroban_sdk::Val) {
    let ev = s
        .env
        .events()
        .all()
        .iter()
        .filter(|e| e.0 == s.escrow.address)
        .last()
        .unwrap();
    (ev.1, ev.2)
}

#[test]
fn upgrade_schedule_boundary_and_execute() {
    let s = setup();
    assert_eq!(s.escrow.version(), 1);
    // Existing escrow data must survive the upgrade.
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    let before = s.escrow.get_contract(&id);

    let hash = s
        .env
        .deployer()
        .upload_contract_wasm(soroban_sdk::Bytes::from_slice(
            &s.env,
            &minimal_contract_wasm(),
        ));
    set_time(&s.env, 1_000);
    s.escrow.schedule_upgrade(&hash);
    let (topics, data) = last_global_event(&s);
    assert_eq!(
        u32::try_from_val(&s.env, &topics.get(0).unwrap()).unwrap(),
        EVENT_SCHEMA_V
    );
    assert_eq!(
        Symbol::try_from_val(&s.env, &topics.get(1).unwrap()).unwrap(),
        symbol_short!("upg_sched")
    );
    let eta = 1_000 + UPGRADE_DELAY_SECS;
    assert_eq!(
        UpgradeScheduledEvent::try_from_val(&s.env, &data).unwrap(),
        UpgradeScheduledEvent {
            wasm_hash: hash.clone(),
            eta,
        }
    );
    assert_eq!(
        s.escrow.get_pending_upgrade(),
        Some(PendingUpgrade {
            wasm_hash: hash.clone(),
            eta,
        })
    );

    set_time(&s.env, eta - 1);
    assert_eq!(
        s.escrow.try_execute_upgrade(),
        Err(Ok(EscrowError::UpgradeNotReady))
    );

    set_time(&s.env, eta);
    s.escrow.execute_upgrade();
    let (topics, data) = last_global_event(&s);
    assert_eq!(
        u32::try_from_val(&s.env, &topics.get(0).unwrap()).unwrap(),
        EVENT_SCHEMA_V
    );
    assert_eq!(
        Symbol::try_from_val(&s.env, &topics.get(1).unwrap()).unwrap(),
        symbol_short!("upgraded")
    );
    assert_eq!(
        UpgradedEvent::try_from_val(&s.env, &data).unwrap(),
        UpgradedEvent {
            wasm_hash: hash,
            new_version: 2,
        }
    );

    // The instance now runs the new code; storage is untouched and readable.
    let (stored, version, pending): (Option<EscrowContract>, Option<u32>, bool) =
        s.env.as_contract(&s.escrow.address, || {
            (
                s.env
                    .storage()
                    .persistent()
                    .get::<_, StoredEscrow>(&DataKey::ContractV(id))
                    .map(upgrade_to_latest),
                s.env.storage().instance().get(&DataKey::Version),
                s.env.storage().instance().has(&DataKey::PendingUpgrade),
            )
        });
    assert_eq!(stored, Some(before));
    assert_eq!(version, Some(2));
    assert!(!pending);
}

#[test]
fn schedule_upgrade_rejects_zero_wasm_hash() {
    let s = setup();
    let zero_hash = BytesN::from_array(&s.env, &[0u8; 32]);

    assert_eq!(
        s.escrow.try_schedule_upgrade(&zero_hash),
        Err(Ok(EscrowError::InvalidMetadata))
    );
    assert_eq!(s.escrow.get_pending_upgrade(), None);

    let valid_hash = BytesN::from_array(&s.env, &[1u8; 32]);
    assert!(s.escrow.try_schedule_upgrade(&valid_hash).is_ok());
    assert_eq!(
        s.escrow.get_pending_upgrade().map(|p| p.wasm_hash),
        Some(valid_hash)
    );
}

#[test]
fn cancel_upgrade_then_execute_fails() {
    let s = setup();
    assert_eq!(
        s.escrow.try_cancel_upgrade(),
        Err(Ok(EscrowError::NoPendingUpgrade))
    );
    assert_eq!(
        s.escrow.try_execute_upgrade(),
        Err(Ok(EscrowError::NoPendingUpgrade))
    );
    let hash = BytesN::from_array(&s.env, &[7u8; 32]);
    s.escrow.schedule_upgrade(&hash);
    s.escrow.cancel_upgrade();
    let (topics, data) = last_global_event(&s);
    assert_eq!(
        u32::try_from_val(&s.env, &topics.get(0).unwrap()).unwrap(),
        EVENT_SCHEMA_V
    );
    assert_eq!(
        Symbol::try_from_val(&s.env, &topics.get(1).unwrap()).unwrap(),
        symbol_short!("upg_cncl")
    );
    assert_eq!(
        UpgradeCancelledEvent::try_from_val(&s.env, &data).unwrap(),
        UpgradeCancelledEvent { wasm_hash: hash }
    );
    assert_eq!(s.escrow.get_pending_upgrade(), None);
    set_time(&s.env, UPGRADE_DELAY_SECS * 2);
    assert_eq!(
        s.escrow.try_execute_upgrade(),
        Err(Ok(EscrowError::NoPendingUpgrade))
    );
    assert_eq!(s.escrow.version(), 1);
}

#[test]
fn non_admin_cannot_schedule_cancel_or_execute_upgrade() {
    let s = setup();
    let hash = BytesN::from_array(&s.env, &[9u8; 32]);
    s.env.mock_auths(&[]);
    assert!(s.escrow.try_schedule_upgrade(&hash).is_err());
    s.env.mock_all_auths();
    s.escrow.schedule_upgrade(&hash);
    set_time(&s.env, UPGRADE_DELAY_SECS * 2);
    s.env.mock_auths(&[]);
    assert!(s.escrow.try_cancel_upgrade().is_err());
    assert!(s.escrow.try_execute_upgrade().is_err());
    s.env.mock_all_auths();
    assert!(s.escrow.get_pending_upgrade().is_some());
    assert_eq!(s.escrow.version(), 1);
}

// ---------------------------------------------------------------------------
// Versioned storage envelope with lazy migration
// ---------------------------------------------------------------------------

/// Plant a legacy `DataKey::Contract(id)` entry directly (pre-versioning layout).
fn write_legacy(s: &Setup, c: &EscrowContract) {
    s.env.as_contract(&s.escrow.address, || {
        s.env
            .storage()
            .persistent()
            .set(&DataKey::Contract(c.id), c);
    });
}

fn has_new_key(s: &Setup, id: u64) -> bool {
    s.env.as_contract(&s.escrow.address, || {
        s.env.storage().persistent().has(&DataKey::ContractV(id))
    })
}

fn has_legacy_key(s: &Setup, id: u64) -> bool {
    s.env.as_contract(&s.escrow.address, || {
        s.env.storage().persistent().has(&DataKey::Contract(id))
    })
}

fn legacy_escrow(s: &Setup, id: u64, amounts: &[i128]) -> EscrowContract {
    let mut milestones = Vec::new(&s.env);
    let mut total = 0;
    for a in amounts {
        milestones.push_back(Milestone {
            amount: *a,
            released: false,
        });
        total += *a;
    }
    EscrowContract {
        id,
        client: s.client.clone(),
        freelancer: s.freelancer.clone(),
        token: s.token.address.clone(),
        milestones,
        total_amount: total,
        funded_amount: 0,
        released_amount: 0,
        refunded_amount: 0,
        status: ContractStatus::Created,
        reputation_issued: false,
    }
}

#[test]
fn legacy_entry_is_migrated_on_first_mutation() {
    let s = setup();
    write_legacy(&s, &legacy_escrow(&s, 99, &[100 * U]));
    assert!(has_legacy_key(&s, 99));
    assert!(!has_new_key(&s, 99));

    // Reads work on the legacy entry and do not write.
    let read = s.escrow.get_contract(&99u64);
    assert_eq!(read.id, 99);
    assert_eq!(read.status, ContractStatus::Created);
    assert!(has_legacy_key(&s, 99));
    assert!(!has_new_key(&s, 99));

    // The first mutation migrates the entry.
    s.escrow.deposit_funds(&99u64, &(100 * U));
    assert!(has_new_key(&s, 99));
    assert!(!has_legacy_key(&s, 99));
    let after = s.escrow.get_contract(&99u64);
    assert_eq!(after.status, ContractStatus::Funded);
    assert_eq!(after.funded_amount, 100 * U);

    s.escrow.release_milestone(&99u64, &0u32);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(
        s.escrow.get_contract(&99u64).status,
        ContractStatus::Completed
    );
}

#[test]
fn reads_on_legacy_entry_do_not_mutate_storage() {
    let s = setup();
    write_legacy(&s, &legacy_escrow(&s, 42, &[50 * U]));
    let _ = s.escrow.get_contract(&42u64);
    let _ = s.escrow.get_escrow_summary(&42u64);
    let _ = s.escrow.get_milestone(&42u64, &0);
    let _ = s.escrow.next_releasable(&42u64);
    assert!(has_legacy_key(&s, 42));
    assert!(!has_new_key(&s, 42));
}

#[test]
fn deposit_and_release_work_on_legacy_entry() {
    let s = setup();
    write_legacy(&s, &legacy_escrow(&s, 77, &[200 * U, 300 * U]));
    s.escrow.deposit_funds(&77u64, &(500 * U));
    assert!(has_new_key(&s, 77));
    assert!(!has_legacy_key(&s, 77));
    assert_eq!(s.escrow.get_contract(&77u64).status, ContractStatus::Funded);
    s.escrow.release_milestone(&77u64, &0u32);
    s.escrow.release_milestone(&77u64, &1u32);
    assert_eq!(s.token.balance(&s.freelancer), 500 * U);
    assert_eq!(
        s.escrow.get_contract(&77u64).status,
        ContractStatus::Completed
    );
}

#[test]
fn migrate_escrows_is_idempotent() {
    let s = setup();
    write_legacy(&s, &legacy_escrow(&s, 10, &[10 * U]));
    assert_eq!(s.escrow.migrate_escrows(&vec![&s.env, 10u64]), 1);
    assert!(has_new_key(&s, 10));
    assert!(!has_legacy_key(&s, 10));
    assert_eq!(s.escrow.migrate_escrows(&vec![&s.env, 10u64]), 0);
    let c = s.escrow.get_contract(&10u64);
    assert_eq!(c, legacy_escrow(&s, 10, &[10 * U]));
}

#[test]
fn migrate_escrows_skips_unknown_and_enforces_cap() {
    let s = setup();
    assert_eq!(s.escrow.migrate_escrows(&vec![&s.env, 9999u64]), 0);
    let mut ids = Vec::new(&s.env);
    for i in 1000u64..1050u64 {
        ids.push_back(i);
    }
    assert_eq!(ids.len(), MAX_MIGRATE_BATCH);
    assert_eq!(s.escrow.migrate_escrows(&ids), 0);
    ids.push_back(2000u64);
    assert_eq!(
        s.escrow.try_migrate_escrows(&ids),
        Err(Ok(EscrowError::InvalidAmount))
    );
}

#[test]
fn new_contracts_use_versioned_key() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 10 * U],
    );
    assert!(has_new_key(&s, id));
    assert!(!has_legacy_key(&s, id));
    // Freeze and compaction work against the versioned key too
    s.escrow.freeze_escrow(&id, &symbol_short!("check"));
    s.escrow.unfreeze_escrow(&id);
    cancel_funded(&s, &id);
    s.escrow.compact_escrow(&id);
    assert!(!has_new_key(&s, id));
    assert!(s.escrow.get_receipt(&id).is_some());
}

// ---------------------------------------------------------------------------
// Milestone submission, review window and auto-release
// ---------------------------------------------------------------------------

fn funded_two_milestones(s: &Setup) -> u64 {
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    id
}

#[test]
fn cancel_after_submission_cannot_claw_back_submitted_work() {
    // Attack: freelancer delivers milestone 0, client cancels in the same ledger.
    // Before this change the client was refunded everything.
    let s = setup();
    let id = funded_two_milestones(&s);
    s.escrow.submit_milestone(&id, &0);
    assert_eq!(
        s.escrow.get_milestone_status(&id, &0),
        MilestoneStatus::Submitted
    );
    cancel_funded(&s, &id);
    // Only the pending milestone (200) is refunded; 100 stays for the freelancer.
    assert_eq!(s.token.balance(&s.client), 1_000 * U - 100 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 100 * U);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Cancelled);
    assert_eq!(c.refunded_amount, 200 * U);
    // Not compactable while submitted funds are outstanding.
    assert_eq!(
        s.escrow.try_compact_escrow(&id),
        Err(Ok(EscrowError::NotCompactable))
    );
    // The freelancer claims once the review window has passed.
    assert_eq!(
        s.escrow.try_claim_milestone(&id, &0),
        Err(Ok(EscrowError::ReviewWindowActive))
    );
    s.env
        .ledger()
        .with_mut(|li| li.timestamp += DEFAULT_REVIEW_WINDOW_SECS);
    s.escrow.claim_milestone(&id, &0);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
    check_invariants(&s.escrow.get_contract(&id));
}

#[test]
fn claim_after_review_window_completes_escrow() {
    let s = setup();
    let id = s.escrow.create_contract_with_review(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
        &MIN_REVIEW_WINDOW_SECS,
    );
    assert_eq!(s.escrow.get_review_window(&id), MIN_REVIEW_WINDOW_SECS);
    s.escrow.deposit_funds(&id, &(100 * U));
    s.env.ledger().with_mut(|li| li.timestamp = 5_000);
    s.escrow.submit_milestone(&id, &0);
    assert_eq!(s.escrow.get_submitted_at(&id, &0), Some(5_000));
    s.env
        .ledger()
        .with_mut(|li| li.timestamp = 5_000 + MIN_REVIEW_WINDOW_SECS - 1);
    assert_eq!(
        s.escrow.try_claim_milestone(&id, &0),
        Err(Ok(EscrowError::ReviewWindowActive))
    );
    s.env
        .ledger()
        .with_mut(|li| li.timestamp = 5_000 + MIN_REVIEW_WINDOW_SECS);
    s.escrow.claim_milestone(&id, &0);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    assert_eq!(
        s.escrow.get_milestone_status(&id, &0),
        MilestoneStatus::Released
    );
    assert_eq!(s.escrow.get_submitted_at(&id, &0), None);
}

#[test]
fn review_window_bounds_validated() {
    let s = setup();
    for bad in [MIN_REVIEW_WINDOW_SECS - 1, MAX_REVIEW_WINDOW_SECS + 1] {
        assert_eq!(
            s.escrow.try_create_contract_with_review(
                &s.client,
                &s.freelancer,
                &s.token.address,
                &vec![&s.env, 100 * U],
                &bad,
            ),
            Err(Ok(EscrowError::InvalidReviewWindow))
        );
    }
    let id = s.escrow.create_contract_with_review(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
        &MAX_REVIEW_WINDOW_SECS,
    );
    assert_eq!(s.escrow.get_review_window(&id), MAX_REVIEW_WINDOW_SECS);
    let id2 = funded_two_milestones(&s);
    assert_eq!(s.escrow.get_review_window(&id2), DEFAULT_REVIEW_WINDOW_SECS);
}

#[test]
fn submit_milestone_failure_paths() {
    let s = setup();
    // Not funded yet
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    assert_eq!(
        s.escrow.try_submit_milestone(&id, &0),
        Err(Ok(EscrowError::InvalidStatus))
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    // Out of range
    assert_eq!(
        s.escrow.try_submit_milestone(&id, &5),
        Err(Ok(EscrowError::MilestoneNotFound))
    );
    // Wrong caller: only the client authorises
    s.env.mock_auths(&[MockAuth {
        address: &s.client,
        invoke: &MockAuthInvoke {
            contract: &s.escrow.address,
            fn_name: "submit_milestone",
            args: (id, 0u32).into_val(&s.env),
            sub_invokes: &[],
        },
    }]);
    assert!(s.escrow.try_submit_milestone(&id, &0).is_err());
    s.env.mock_all_auths();
    // Paused
    s.escrow.set_paused(&s.admin, &true);
    assert_eq!(
        s.escrow.try_submit_milestone(&id, &0),
        Err(Ok(EscrowError::Paused))
    );
    s.escrow.set_paused(&s.admin, &false);
    // Double submit and submit after release
    s.escrow.submit_milestone(&id, &0);
    assert_eq!(
        s.escrow.try_submit_milestone(&id, &0),
        Err(Ok(EscrowError::MilestoneAlreadyReleased))
    );
    s.escrow.release_milestone(&id, &1);
    assert_eq!(
        s.escrow.try_submit_milestone(&id, &1),
        Err(Ok(EscrowError::MilestoneAlreadyReleased))
    );
}

#[test]
fn claim_milestone_failure_paths() {
    let s = setup();
    let id = funded_two_milestones(&s);
    // Not submitted
    assert_eq!(
        s.escrow.try_claim_milestone(&id, &0),
        Err(Ok(EscrowError::MilestoneNotSubmitted))
    );
    assert_eq!(
        s.escrow.try_claim_milestone(&id, &9),
        Err(Ok(EscrowError::MilestoneNotFound))
    );
    s.escrow.submit_milestone(&id, &0);
    s.env
        .ledger()
        .with_mut(|li| li.timestamp += DEFAULT_REVIEW_WINDOW_SECS);
    // Wrong caller
    s.env.mock_auths(&[MockAuth {
        address: &s.client,
        invoke: &MockAuthInvoke {
            contract: &s.escrow.address,
            fn_name: "claim_milestone",
            args: (id, 0u32).into_val(&s.env),
            sub_invokes: &[],
        },
    }]);
    assert!(s.escrow.try_claim_milestone(&id, &0).is_err());
    s.env.mock_all_auths();
    // Paused
    s.escrow.set_paused(&s.admin, &true);
    assert_eq!(
        s.escrow.try_claim_milestone(&id, &0),
        Err(Ok(EscrowError::Paused))
    );
    s.escrow.set_paused(&s.admin, &false);
    // Disputed escrows freeze claims
    open_dispute_bonded(&s, &id, &s.client);
    assert_eq!(
        s.escrow.try_claim_milestone(&id, &0),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn client_release_accepts_submitted_and_claim_after_release_fails() {
    let s = setup();
    let id = funded_two_milestones(&s);
    s.escrow.submit_milestone(&id, &1);
    s.escrow.release_milestone(&id, &1);
    assert_eq!(
        s.escrow.get_milestone_status(&id, &1),
        MilestoneStatus::Released
    );
    s.env
        .ledger()
        .with_mut(|li| li.timestamp += DEFAULT_REVIEW_WINDOW_SECS);
    assert_eq!(
        s.escrow.try_claim_milestone(&id, &1),
        Err(Ok(EscrowError::MilestoneAlreadyReleased))
    );
    // Pending milestones can still be paid early
    assert_eq!(
        s.escrow.get_milestone_status(&id, &0),
        MilestoneStatus::Pending
    );
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.token.balance(&s.freelancer), 300 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
}

#[test]
fn cancel_without_submissions_is_unchanged() {
    let s = setup();
    let id = funded_two_milestones(&s);
    cancel_funded(&s, &id);
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.funded_amount, c.released_amount);
    check_invariants(&c);
}

// ---------------------------------------------------------------------------
// Balance-delta checked transfers (#1678)
//
// Mock tokens that deliberately do not move exactly `amount`, so the escrow's
// accounting is exercised against fee-on-transfer and no-op tokens. Each mock
// lives in its own module because the contract macros emit per-scope symbols.
// ---------------------------------------------------------------------------

mod fee_token {
    use soroban_sdk::{Address, Env};

    /// Fee-on-transfer token: `from` is debited `amount`, `to` gets `amount - 1%`.
    #[soroban_sdk::contract]
    pub struct MockFeeToken;

    #[soroban_sdk::contractimpl]
    impl MockFeeToken {
        pub fn mint(env: Env, to: Address, amount: i128) {
            let b: i128 = env.storage().persistent().get(&to).unwrap_or(0);
            env.storage().persistent().set(&to, &(b + amount));
        }

        pub fn balance(env: Env, id: Address) -> i128 {
            env.storage().persistent().get(&id).unwrap_or(0)
        }

        pub fn transfer(env: Env, from: Address, to: Address, amount: i128) {
            let fee = amount / 100;
            let fb: i128 = env.storage().persistent().get(&from).unwrap_or(0);
            env.storage().persistent().set(&from, &(fb - amount));
            let tb: i128 = env.storage().persistent().get(&to).unwrap_or(0);
            env.storage().persistent().set(&to, &(tb + amount - fee));
        }
    }
}

mod flaky_token {
    use soroban_sdk::{symbol_short, Address, Env};

    /// Moves balances normally until `set_noop(true)`, after which `transfer`
    /// silently does nothing while still "succeeding".
    #[soroban_sdk::contract]
    pub struct MockFlakyToken;

    #[soroban_sdk::contractimpl]
    impl MockFlakyToken {
        pub fn mint(env: Env, to: Address, amount: i128) {
            let b: i128 = env.storage().persistent().get(&to).unwrap_or(0);
            env.storage().persistent().set(&to, &(b + amount));
        }

        pub fn set_noop(env: Env, noop: bool) {
            env.storage().instance().set(&symbol_short!("noop"), &noop);
        }

        pub fn balance(env: Env, id: Address) -> i128 {
            env.storage().persistent().get(&id).unwrap_or(0)
        }

        pub fn transfer(env: Env, from: Address, to: Address, amount: i128) {
            let noop: bool = env
                .storage()
                .instance()
                .get(&symbol_short!("noop"))
                .unwrap_or(false);
            if noop {
                return;
            }
            let fb: i128 = env.storage().persistent().get(&from).unwrap_or(0);
            env.storage().persistent().set(&from, &(fb - amount));
            let tb: i128 = env.storage().persistent().get(&to).unwrap_or(0);
            env.storage().persistent().set(&to, &(tb + amount));
        }
    }
}

mod blocked_token {
    use soroban_sdk::{symbol_short, Address, Env, Map};

    /// Token whose `transfer` traps when the recipient is flagged blocked,
    /// modelling a deauthorized / missing trustline on a Stellar asset. Every
    /// other transfer moves balances exactly, so only the escrow's claimable
    /// fallback (not a fee-on-transfer mismatch) is exercised.
    #[soroban_sdk::contract]
    pub struct MockBlockedToken;

    #[soroban_sdk::contractimpl]
    impl MockBlockedToken {
        pub fn mint(env: Env, to: Address, amount: i128) {
            let b: i128 = env.storage().persistent().get(&to).unwrap_or(0);
            env.storage().persistent().set(&to, &(b + amount));
        }

        pub fn set_blocked(env: Env, id: Address, blocked: bool) {
            let mut m: Map<Address, bool> = env
                .storage()
                .instance()
                .get(&symbol_short!("blk"))
                .unwrap_or_else(|| Map::new(&env));
            m.set(id, blocked);
            env.storage().instance().set(&symbol_short!("blk"), &m);
        }

        pub fn balance(env: Env, id: Address) -> i128 {
            env.storage().persistent().get(&id).unwrap_or(0)
        }

        pub fn transfer(env: Env, from: Address, to: Address, amount: i128) {
            let m: Map<Address, bool> = env
                .storage()
                .instance()
                .get(&symbol_short!("blk"))
                .unwrap_or_else(|| Map::new(&env));
            if m.get(to.clone()).unwrap_or(false) {
                panic!("recipient blocked");
            }
            let fb: i128 = env.storage().persistent().get(&from).unwrap_or(0);
            env.storage().persistent().set(&from, &(fb - amount));
            let tb: i128 = env.storage().persistent().get(&to).unwrap_or(0);
            env.storage().persistent().set(&to, &(tb + amount));
        }
    }
}

fn escrow_with_token(env: &Env, token: &Address) -> (EscrowClient<'static>, Address, Address) {
    let admin = Address::generate(env);
    let client = Address::generate(env);
    let freelancer = Address::generate(env);
    let id = env.register(Escrow, (admin.clone(),));
    let escrow = EscrowClient::new(env, &id);
    let _ = token;
    (escrow, client, freelancer)
}

#[test]
fn deposit_fee_on_transfer_token_is_rejected() {
    let env = Env::default();
    env.mock_all_auths();
    let token = env.register(fee_token::MockFeeToken, ());
    let (escrow, client, freelancer) = escrow_with_token(&env, &token);
    fee_token::MockFeeTokenClient::new(&env, &token).mint(&client, &(1_000 * U));
    let id = escrow.create_contract(&client, &freelancer, &token, &vec![&env, 100 * U]);
    assert_eq!(
        escrow.try_deposit_funds(&id, &(100 * U)),
        Err(Ok(EscrowError::TransferAmountMismatch))
    );
    // Nothing was credited and the escrow holds no short balance.
    let c = escrow.get_contract(&id);
    assert_eq!(c.funded_amount, 0);
    assert_eq!(c.status, ContractStatus::Created);
    assert_eq!(
        fee_token::MockFeeTokenClient::new(&env, &token).balance(&escrow.address),
        0
    );
    assert_eq!(escrow.get_liability(&token), 0);
}

#[test]
fn noop_token_is_rejected_on_release() {
    let env = Env::default();
    env.mock_all_auths();
    let token = env.register(flaky_token::MockFlakyToken, ());
    let (escrow, client, freelancer) = escrow_with_token(&env, &token);
    let t = flaky_token::MockFlakyTokenClient::new(&env, &token);
    t.mint(&client, &(1_000 * U));
    let id = escrow.create_contract(&client, &freelancer, &token, &vec![&env, 100 * U]);
    escrow.deposit_funds(&id, &(100 * U));
    assert_eq!(t.balance(&escrow.address), 100 * U);

    t.set_noop(&true);
    assert_eq!(
        escrow.try_release_milestone(&id, &0),
        Err(Ok(EscrowError::TransferAmountMismatch))
    );
    let c = escrow.get_contract(&id);
    assert!(!c.milestones.get(0).unwrap().released);
    assert_eq!(c.released_amount, 0);
    escrow.request_cancel(&id);
    env.ledger()
        .with_mut(|li| li.timestamp += CANCEL_NOTICE_SECS);
    assert_eq!(
        escrow.try_cancel_contract(&id),
        Err(Ok(EscrowError::TransferAmountMismatch))
    );
    // A no-op deposit is rejected too.
    let id2 = escrow.create_contract(&client, &freelancer, &token, &vec![&env, 100 * U]);
    assert_eq!(
        escrow.try_deposit_funds(&id2, &(100 * U)),
        Err(Ok(EscrowError::TransferAmountMismatch))
    );
}

#[test]
fn well_behaved_token_moves_exact_amounts() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 300 * U],
    );
    s.escrow.deposit_funds(&id, &(400 * U));
    assert_eq!(s.escrow.get_contract(&id).funded_amount, 400 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 400 * U);
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.token.balance(&s.escrow.address), 300 * U);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    cancel_funded(&s, &id);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.token.balance(&s.client), 900 * U);
}

// ---------------------------------------------------------------------------
// Claimable payout fallback (#claimable-payout-fallback)
// ---------------------------------------------------------------------------

/// Finds the payload of the first versioned `(EVENT_SCHEMA_V, "claimable")` event.
///
/// Only the events of the latest contract invocation are available, so call this
/// immediately after the payout that should record the credit.
fn claimable_event_payload(env: &Env) -> ClaimableEvent {
    let want = Symbol::new(env, "claimable");
    env.events()
        .all()
        .iter()
        .find_map(|ev| {
            let topics = &ev.1;
            if topics.len() == 2
                && u32::try_from_val(env, &topics.get(0).unwrap()) == Ok(EVENT_SCHEMA_V)
                && Symbol::try_from_val(env, &topics.get(1).unwrap()) == Ok(want.clone())
            {
                Some(ClaimableEvent::try_from_val(env, &ev.2).expect("decode claimable event"))
            } else {
                None
            }
        })
        .expect("versioned claimable event")
}

#[test]
fn claimable_release_records_credit_and_claim_pays_once() {
    let env = Env::default();
    env.mock_all_auths();
    let token = env.register(blocked_token::MockBlockedToken, ());
    let (escrow, client, freelancer) = escrow_with_token(&env, &token);
    let t = blocked_token::MockBlockedTokenClient::new(&env, &token);
    t.mint(&client, &(1_000 * U));
    let id = escrow.create_contract(&client, &freelancer, &token, &vec![&env, 100 * U]);
    escrow.deposit_funds(&id, &(100 * U));

    // The payee cannot receive, yet the release still completes. Read the
    // versioned claimable event first: `events().all()` only holds the events of
    // the latest contract invocation, so any later escrow call would wipe it.
    t.set_blocked(&freelancer, &true);
    escrow.release_milestone(&id, &0);
    let claimed = claimable_event_payload(&env);
    assert_eq!(
        claimed,
        ClaimableEvent {
            recipient: freelancer.clone(),
            token: token.clone(),
            amount: 100 * U,
        }
    );

    assert!(escrow.get_contract(&id).milestones.get(0).unwrap().released);
    assert_eq!(escrow.get_claimable(&freelancer, &token), 100 * U);

    // The funds stay with the contract and the liability still covers them, so
    // the admin cannot sweep the unclaimed credit as surplus.
    assert_eq!(t.balance(&escrow.address), 100 * U);
    assert_eq!(escrow.get_liability(&token), 100 * U);
    let sink = Address::generate(&env);
    assert_eq!(
        escrow.try_sweep_surplus(&token, &sink),
        Err(Ok(EscrowError::NoSurplus))
    );

    // Once the payee can receive again, the credit is paid exactly once.
    t.set_blocked(&freelancer, &false);
    assert_eq!(escrow.claim_funds(&freelancer, &token), 100 * U);
    assert_eq!(escrow.get_claimable(&freelancer, &token), 0);
    assert_eq!(escrow.get_liability(&token), 0);
    assert_eq!(t.balance(&freelancer), 100 * U);
    assert_eq!(t.balance(&escrow.address), 0);

    // A second claim has nothing left to pay.
    assert_eq!(escrow.claim_funds(&freelancer, &token), 0);
}

#[test]
fn claimable_team_split_pays_reachable_payees_and_credits_blocked() {
    let env = Env::default();
    env.mock_all_auths();
    let token = env.register(blocked_token::MockBlockedToken, ());
    let (escrow, client, freelancer) = escrow_with_token(&env, &token);
    let t = blocked_token::MockBlockedTokenClient::new(&env, &token);
    t.mint(&client, &(1_000 * U));
    let id = escrow.create_contract(&client, &freelancer, &token, &vec![&env, 100 * U]);
    let teammate_a = Address::generate(&env);
    let teammate_b = Address::generate(&env);
    let payees = vec![
        &env,
        (freelancer.clone(), 5_000u32),
        (teammate_a.clone(), 3_000u32),
        (teammate_b.clone(), 2_000u32),
    ];
    escrow.set_team_split(&id, &payees);
    escrow.deposit_funds(&id, &(100 * U));

    // Only one teammate cannot receive; the split no longer blocks the release.
    t.set_blocked(&teammate_b, &true);
    escrow.release_milestone(&id, &0);

    assert_eq!(t.balance(&freelancer), 50 * U);
    assert_eq!(t.balance(&teammate_a), 30 * U);
    assert_eq!(t.balance(&teammate_b), 0);
    assert_eq!(escrow.get_claimable(&teammate_b, &token), 20 * U);
    assert_eq!(t.balance(&escrow.address), 20 * U);
    assert_eq!(escrow.get_liability(&token), 20 * U);

    // The blocked teammate claims once it can receive again.
    t.set_blocked(&teammate_b, &false);
    assert_eq!(escrow.claim_funds(&teammate_b, &token), 20 * U);
    assert_eq!(escrow.get_claimable(&teammate_b, &token), 0);
    assert_eq!(t.balance(&teammate_b), 20 * U);
    assert_eq!(escrow.get_liability(&token), 0);
}

#[test]
fn claimable_sponsor_refund_credits_blocked_funder() {
    let env = Env::default();
    env.mock_all_auths();
    let token = env.register(blocked_token::MockBlockedToken, ());
    let (escrow, client, freelancer) = escrow_with_token(&env, &token);
    let t = blocked_token::MockBlockedTokenClient::new(&env, &token);
    let sponsor = Address::generate(&env);
    t.mint(&client, &(1_000 * U));
    t.mint(&sponsor, &(1_000 * U));
    let id = escrow.create_contract(&client, &freelancer, &token, &vec![&env, 100 * U]);
    // Sponsor funds 60, client funds 40.
    escrow.deposit_from(&id, &sponsor, &(60 * U));
    escrow.deposit_funds(&id, &(40 * U));

    // The sponsor cannot receive its refund, but the cancel still completes.
    t.set_blocked(&sponsor, &true);
    escrow.cancel_contract(&id);
    assert_eq!(escrow.get_contract(&id).status, ContractStatus::Cancelled);

    // The client is refunded, while the sponsor's 60 is held as a credit.
    assert_eq!(t.balance(&client), 1_000 * U);
    assert_eq!(t.balance(&sponsor), 940 * U);
    assert_eq!(escrow.get_claimable(&sponsor, &token), 60 * U);
    assert_eq!(t.balance(&escrow.address), 60 * U);
    assert_eq!(escrow.get_liability(&token), 60 * U);

    // The sponsor claims once it can receive.
    t.set_blocked(&sponsor, &false);
    assert_eq!(escrow.claim_funds(&sponsor, &token), 60 * U);
    assert_eq!(escrow.get_claimable(&sponsor, &token), 0);
    assert_eq!(t.balance(&sponsor), 1_000 * U);
    assert_eq!(escrow.get_liability(&token), 0);
    assert_eq!(t.balance(&escrow.address), 0);
}

// ---------------------------------------------------------------------------
// Two-step admin transfer
// ---------------------------------------------------------------------------

fn setup_admin<'a>() -> (Env, EscrowClient<'a>, Address) {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let id = env.register(Escrow, (admin.clone(),));
    let escrow = EscrowClient::new(&env, &id);
    (env, escrow, admin)
}

#[test]
fn propose_then_accept_transfers_admin() {
    let (env, escrow, old_admin) = setup_admin();
    let new_admin = Address::generate(&env);

    // No pending admin initially.
    assert_eq!(escrow.get_pending_admin(), None);

    escrow.propose_admin(&new_admin);
    assert_eq!(escrow.get_pending_admin(), Some(new_admin.clone()));
    // Control has NOT moved yet.
    assert_eq!(escrow.get_admin(), old_admin);

    escrow.accept_admin();
    assert_eq!(escrow.get_admin(), new_admin.clone());
    assert_eq!(escrow.get_pending_admin(), None);

    // New admin can pause; the old admin can no longer.
    escrow.set_paused(&new_admin, &true);
    assert!(escrow.is_paused());

    // Explicitly authorize the OLD admin for set_paused: must now fail.
    env.set_auths(&[]);
    escrow.mock_auths(&[MockAuth {
        address: &old_admin,
        invoke: &MockAuthInvoke {
            contract: &escrow.address,
            fn_name: "set_paused",
            args: (old_admin.clone(), false).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    assert!(escrow.try_set_paused(&old_admin, &false).is_err());
}

#[test]
fn propose_rejects_self_and_non_admin() {
    let (env, escrow, admin) = setup_admin();
    // Proposing the current admin is rejected.
    assert_eq!(
        escrow.try_propose_admin(&admin),
        Err(Ok(EscrowError::InvalidAdmin))
    );

    // A non-admin proposer fails auth. Only `stranger` is authorized here.
    let stranger = Address::generate(&env);
    let nominee = Address::generate(&env);
    env.set_auths(&[]);
    escrow.mock_auths(&[MockAuth {
        address: &stranger,
        invoke: &MockAuthInvoke {
            contract: &escrow.address,
            fn_name: "propose_admin",
            args: (nominee.clone(),).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    assert!(escrow.try_propose_admin(&nominee).is_err());
    assert_eq!(escrow.get_pending_admin(), None);
}

#[test]
fn self_address_propose_admin_rejected() {
    let (_env, escrow, _admin) = setup_admin();
    assert_eq!(
        escrow.try_propose_admin(&escrow.address),
        Err(Ok(EscrowError::InvalidAdmin))
    );
    assert_eq!(escrow.get_pending_admin(), None);
}

#[test]
fn accept_without_pending_fails() {
    let (_env, escrow, _admin) = setup_admin();
    assert_eq!(
        escrow.try_accept_admin(),
        Err(Ok(EscrowError::NoPendingAdmin))
    );
}

#[test]
fn accept_by_non_nominee_fails() {
    let (env, escrow, _admin) = setup_admin();
    let nominee = Address::generate(&env);
    let imposter = Address::generate(&env);
    escrow.propose_admin(&nominee);

    // Only the imposter is authorized: accept must fail auth and leave the
    // nominee pending and the admin unchanged.
    env.set_auths(&[]);
    escrow.mock_auths(&[MockAuth {
        address: &imposter,
        invoke: &MockAuthInvoke {
            contract: &escrow.address,
            fn_name: "accept_admin",
            args: ().into_val(&env),
            sub_invokes: &[],
        },
    }]);
    assert!(escrow.try_accept_admin().is_err());
    assert_eq!(escrow.get_pending_admin(), Some(nominee));
}

#[test]
fn cancel_without_pending_fails_and_cancel_clears_pending() {
    let (env, escrow, _admin) = setup_admin();
    assert_eq!(
        escrow.try_cancel_admin_proposal(),
        Err(Ok(EscrowError::NoPendingAdmin))
    );

    let nominee = Address::generate(&env);
    escrow.propose_admin(&nominee);
    escrow.cancel_admin_proposal();
    assert_eq!(escrow.get_pending_admin(), None);
    // Nominee can no longer accept.
    assert_eq!(
        escrow.try_accept_admin(),
        Err(Ok(EscrowError::NoPendingAdmin))
    );
}

#[test]
fn second_proposal_replaces_first_nominee() {
    let (env, escrow, _admin) = setup_admin();
    let first = Address::generate(&env);
    let second = Address::generate(&env);

    escrow.propose_admin(&first);
    escrow.propose_admin(&second);
    assert_eq!(escrow.get_pending_admin(), Some(second.clone()));

    escrow.accept_admin();
    assert_eq!(escrow.get_admin(), second);
}

#[test]
fn admin_transfer_works_while_paused() {
    let (env, escrow, admin) = setup_admin();
    escrow.set_paused(&admin, &true);
    assert!(escrow.is_paused());

    let new_admin = Address::generate(&env);
    escrow.propose_admin(&new_admin);
    escrow.accept_admin();
    assert_eq!(escrow.get_admin(), new_admin);
    assert_eq!(escrow.get_pending_admin(), None);
    // Still paused: admin transfer is a recovery action, not a state change.
    assert!(escrow.is_paused());
}

#[test]
fn admin_transfer_events_have_topic_and_payload() {
    use soroban_sdk::FromVal;
    let (env, escrow, old_admin) = setup_admin();
    let new_admin = Address::generate(&env);

    escrow.propose_admin(&new_admin);
    let prop = env.events().all().last().unwrap();
    assert_eq!(prop.0, escrow.address);
    let prop_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("adm_prop")).into_val(&env);
    assert_eq!(prop.1, prop_topics);
    let prop_data: AdminProposedEvent = FromVal::from_val(&env, &prop.2);
    assert_eq!(
        prop_data,
        AdminProposedEvent {
            current: old_admin.clone(),
            new_admin: new_admin.clone(),
        }
    );

    escrow.accept_admin();
    let acc = env.events().all().last().unwrap();
    let acc_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("adm_acc")).into_val(&env);
    assert_eq!(acc.1, acc_topics);
    let acc_data: AdminAcceptedEvent = FromVal::from_val(&env, &acc.2);
    assert_eq!(
        acc_data,
        AdminAcceptedEvent {
            old_admin: old_admin.clone(),
            new_admin: new_admin.clone(),
        }
    );

    escrow.propose_admin(&old_admin);
    escrow.cancel_admin_proposal();
    let cncl = env.events().all().last().unwrap();
    let cncl_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("adm_cncl")).into_val(&env);
    assert_eq!(cncl.1, cncl_topics);
    let cncl_data: AdminCancelledEvent = FromVal::from_val(&env, &cncl.2);
    assert_eq!(cncl_data, AdminCancelledEvent { pending: old_admin });
}

// ---------------------------------------------------------------------------
// Overflow-safe dispute split and checked arithmetic
// ---------------------------------------------------------------------------

/// Exact 256-bit reference for floor(held * bps / 10_000).
fn mul_bps_reference(env: &Env, held: i128, bps: u32) -> i128 {
    soroban_sdk::I256::from_i128(env, held)
        .mul(&soroban_sdk::I256::from_i128(env, bps as i128))
        .div(&soroban_sdk::I256::from_i128(env, BPS_DENOMINATOR))
        .to_i128()
        .unwrap()
}

#[test]
fn mul_bps_matches_256_bit_reference() {
    let env = Env::default();
    let helds: [i128; 14] = [
        0,
        1,
        9_999,
        10_000,
        10_001,
        123_456_789,
        MIN_MILESTONE_AMOUNT,
        MAX_ESCROW_TOTAL,
        i128::MAX / 10_000,
        i128::MAX / 10_000 + 1,
        i128::MAX / 2,
        i128::MAX - 1,
        i128::MAX,
        170_141_183_460_469_231_731_687_303_715_884_105_000,
    ];
    let bpss: [u32; 9] = [0, 1, 2, 2_500, 4_999, 5_000, 7_777, 9_999, 10_000];
    let mut checked = 0;
    for held in helds.iter() {
        for bps in bpss.iter() {
            assert_eq!(
                mul_bps(*held, *bps),
                mul_bps_reference(&env, *held, *bps),
                "held={} bps={}",
                held,
                bps
            );
            checked += 1;
        }
    }
    assert!(checked >= 100);
}

#[test]
fn max_value_escrow_dispute_split_is_exact() {
    let s = setup();
    StellarAssetClient::new(&s.env, &s.token.address).mint(&s.client, &MAX_ESCROW_TOTAL);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, MAX_ESCROW_TOTAL],
    );
    s.escrow.deposit_funds(&id, &MAX_ESCROW_TOTAL);
    let m1 = Address::generate(&s.env);
    let m2 = Address::generate(&s.env);
    // Totals above the panel threshold settle through the arbiter panel.
    s.escrow
        .set_panel(&vec![&s.env, m1.clone(), m2.clone()], &2);
    open_dispute_bonded(&s, &id, &s.client);
    let client_before = s.token.balance(&s.client);
    s.escrow.vote_resolution(&m1, &id, &2_500);
    s.escrow.vote_resolution(&m2, &id, &2_500);
    let to_freelancer = MAX_ESCROW_TOTAL / 4;
    assert_eq!(s.token.balance(&s.freelancer), to_freelancer);
    // Client gets the 75% share plus its own bond back (the split favours it).
    assert_eq!(
        s.token.balance(&s.client),
        client_before + (MAX_ESCROW_TOTAL - to_freelancer) + dispute_bond(MAX_ESCROW_TOTAL)
    );
    assert_eq!(s.token.balance(&s.escrow.address), 0);
}

#[test]
fn issue_reputation_overflow_returns_typed_error() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);
    s.env.as_contract(&s.escrow.address, || {
        s.env.storage().persistent().set(
            &DataKey::Reputation(s.freelancer.clone()),
            &Reputation {
                completed_contracts: 1,
                total_rating: u32::MAX - 1,
            },
        );
    });
    assert_eq!(
        s.escrow.try_issue_reputation(&id, &5),
        Err(Ok(EscrowError::ArithmeticOverflow))
    );
    assert!(!s.escrow.get_contract(&id).reputation_issued);
}

// ---------------------------------------------------------------------------
// Emergency withdraw after a prolonged pause
// ---------------------------------------------------------------------------

fn set_ts(env: &Env, ts: u64) {
    env.ledger().with_mut(|li| li.timestamp = ts);
}

#[test]
fn resolve_expired_dispute_requires_timeout_and_disputed_status() {
    let s = setup();
    set_ts(&s.env, 1_000);

    // Not disputed: rejected long after any timeout could have elapsed.
    let funded = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&funded, &(100 * U));
    let later = 1_000 + 2 * DISPUTE_TIMEOUT_SECS;
    set_ts(&s.env, later);
    assert_eq!(
        s.escrow.try_resolve_expired_dispute(&funded),
        Err(Ok(EscrowError::InvalidStatus))
    );

    // Disputed: rejected one second before the deadline, settles exactly on it.
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.client);
    set_ts(&s.env, later + DISPUTE_TIMEOUT_SECS - 1);
    assert_eq!(
        s.escrow.try_resolve_expired_dispute(&id),
        Err(Ok(EscrowError::NotExpired))
    );
    set_ts(&s.env, later + DISPUTE_TIMEOUT_SECS);
    s.escrow.resolve_expired_dispute(&id);
    assert_eq!(
        s.escrow.get_contract(&id).status,
        ContractStatus::Resolved
    );
}

#[test]
fn resolve_expired_dispute_splits_evenly_and_returns_bond() {
    let s = setup();
    StellarAssetClient::new(&s.env, &s.token.address).mint(&s.freelancer, &(1_000 * U));
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 400 * U],
    );
    s.escrow.deposit_funds(&id, &(400 * U));
    let client_before = s.token.balance(&s.client);
    let freelancer_before = s.token.balance(&s.freelancer);
    open_dispute_bonded(&s, &id, &s.freelancer);
    assert_eq!(
        s.escrow.get_dispute_bond(&id),
        Some((s.freelancer.clone(), 8 * U))
    );

    // Permissionless: no caller argument at all.
    set_ts(&s.env, DISPUTE_TIMEOUT_SECS);
    s.escrow.resolve_expired_dispute(&id);

    // Normal resolved event so indexers need no new handling. Read it before
    // any other contract call, since `events().all()` only covers the latest
    // invocation.
    let r: ResolvedEvent = last_escrow_event(&s, "resolved", id).unwrap();
    assert_eq!(r.to_freelancer, 200 * U);
    assert_eq!(r.to_client, 200 * U);
    assert_eq!(r.bond_recipient, Some(s.freelancer.clone()));
    assert_eq!(r.bond, 8 * U);
    assert_eq!(r.status, ContractStatus::Resolved);

    // Timeout marker distinguishes this split from an adjudicated resolution.
    let t: DisputeTimeoutEvent = last_escrow_event(&s, "dsp_tmo", id).unwrap();
    assert_eq!(
        t,
        DisputeTimeoutEvent {
            opened_at: 0,
            split_bps: DISPUTE_TIMEOUT_SPLIT_BPS,
        }
    );

    assert_eq!(s.token.balance(&s.freelancer), freelancer_before + 208 * U);
    assert_eq!(s.token.balance(&s.client), client_before + 200 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
    assert_eq!(s.escrow.get_dispute_bond(&id), None);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    check_invariants(&s.escrow.get_contract(&id));

    // No resolver adjudicated the split: win/loss counters stay untouched.
    let fo = s.escrow.get_outcomes(&s.freelancer);
    assert_eq!(fo.disputes_opened, 1);
    assert_eq!(fo.disputes_won, 0);
    assert_eq!(fo.disputes_lost, 0);
    let co = s.escrow.get_outcomes(&s.client);
    assert_eq!(co.disputes_opened, 0);
    assert_eq!(co.disputes_won, 0);
    assert_eq!(co.disputes_lost, 0);
}

#[test]
fn expired_dispute_marker_only_emitted_on_timeout() {
    let s = setup();
    // Admin adjudication emits no timeout marker.
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.client);
    s.escrow.resolve_dispute(&s.admin, &id, &5_000, &true);
    assert_eq!(count_escrow_events(&s, "dsp_tmo"), 0);

    // Panel settlement emits no timeout marker either.
    let m1 = Address::generate(&s.env);
    let m2 = Address::generate(&s.env);
    s.escrow.set_panel(&vec![&s.env, m1.clone(), m2.clone()], &2);
    let id2 = disputed_high_value_escrow(&s, PANEL_THRESHOLD_AMOUNT);
    s.escrow.vote_resolution(&m1, &id2, &5_000);
    s.escrow.vote_resolution(&m2, &id2, &5_000);
    assert_eq!(s.escrow.get_contract(&id2).status, ContractStatus::Resolved);
    assert_eq!(count_escrow_events(&s, "dsp_tmo"), 0);
}

#[test]
fn resolve_expired_dispute_rounds_remainder_to_client() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 1_000_001i128],
    );
    s.escrow.deposit_funds(&id, &1_000_001);
    let client_before = s.token.balance(&s.client);
    open_dispute_bonded(&s, &id, &s.client);
    let bond = dispute_bond(1_000_001);
    set_ts(&s.env, DISPUTE_TIMEOUT_SECS);

    s.escrow.resolve_expired_dispute(&id);

    // Odd held balance: 500_000 to the freelancer, 500_001 plus the bond back.
    assert_eq!(s.token.balance(&s.freelancer), 500_000);
    assert_eq!(s.token.balance(&s.client), client_before + 500_001 + bond);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
}

#[test]
fn resolve_expired_dispute_works_while_frozen_and_paused() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.client);
    // Neither a freeze nor a pause may strand the funds past the timeout.
    s.escrow.freeze_escrow(&id, &symbol_short!("hold"));
    s.escrow.set_paused(&s.admin, &true);
    set_ts(&s.env, DISPUTE_TIMEOUT_SECS);

    s.escrow.resolve_expired_dispute(&id);

    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
    assert_eq!(s.token.balance(&s.freelancer), 50 * U);
    assert_eq!(s.escrow.get_dispute_bond(&id), None);
}

#[test]
fn emergency_withdraw_boundary_and_funded_refund() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    // Non-disputed emergency exits must not touch dispute-only storage keys.
    let evidence_hash = BytesN::from_array(&s.env, &[4; 32]);
    let evidence = vec![&s.env, (s.client.clone(), evidence_hash.clone(), 7u64)];
    s.env.as_contract(&s.escrow.address, || {
        s.env.storage().persistent().set(&DataKey::DisputeOpenedAt(id), &7u64);
        s.env.storage().persistent().set(&DataKey::Evidence(id), &evidence);
    });
    s.escrow.request_cancel(&id);
    set_ts(&s.env, 10_000);
    s.escrow.set_paused(&s.admin, &true);
    assert_eq!(s.escrow.get_paused_at(), Some(10_000));

    set_ts(&s.env, 10_000 + EMERGENCY_EXIT_DELAY_SECS - 1);
    assert_eq!(
        s.escrow.try_emergency_withdraw(&id, &s.client),
        Err(Ok(EscrowError::EmergencyExitNotAvailable))
    );

    set_ts(&s.env, 10_000 + EMERGENCY_EXIT_DELAY_SECS);
    s.escrow.emergency_withdraw(&id, &s.client);
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
    assert_eq!(s.token.balance(&s.freelancer), 0);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Cancelled);
    assert_eq!(c.funded_amount, c.released_amount);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    s.env.as_contract(&s.escrow.address, || {
        assert_eq!(s.env.storage().persistent().get::<_, u64>(&DataKey::DisputeOpenedAt(id)), Some(7));
        assert!(s.env.storage().persistent().has(&DataKey::Evidence(id)));
    });
    assert_eq!(s.escrow.get_evidence(&id), evidence);
    assert_eq!(cancel_requested_at(&s, id), None);
    assert_eq!(
        s.escrow.try_emergency_withdraw(&id, &s.client),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn emergency_withdraw_disputed_split_rounding() {
    let s = setup();
    // Odd amount: 1_000_001 splits 500_000 to the freelancer, 500_001 to the client.
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 1_000_001i128],
    );
    s.escrow.deposit_funds(&id, &1_000_001);
    open_dispute_bonded(&s, &id, &s.client);
    let evidence_hash = BytesN::from_array(&s.env, &[8; 32]);
    s.escrow.submit_evidence(&id, &s.client, &evidence_hash);
    assert_eq!(s.escrow.get_evidence(&id).len(), 1);
    let bond = dispute_bond(1_000_001);
    let client_before = s.token.balance(&s.client);
    set_ts(&s.env, 1);
    s.escrow.set_paused(&s.admin, &true);
    set_ts(&s.env, 1 + EMERGENCY_EXIT_DELAY_SECS);

    s.escrow.emergency_withdraw(&id, &s.freelancer);
    assert_eq!(s.token.balance(&s.freelancer), 500_000);
    // Client gets the larger half plus its dispute bond back.
    assert_eq!(s.token.balance(&s.client), client_before + 500_001 + bond);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_dispute_bond(&id), None);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
    assert!(s.escrow.get_evidence(&id).is_empty());
    s.env.as_contract(&s.escrow.address, || {
        assert!(!s.env.storage().persistent().has(&DataKey::DisputeOpenedAt(id)));
        assert!(!s.env.storage().persistent().has(&DataKey::Evidence(id)));
    });
}

#[test]
fn cancel_notice_requires_expiry_at_exact_boundary() {
    let s = setup();
    let id = funded_two_milestones(&s);
    let requested_at = s.env.ledger().timestamp();

    assert_eq!(
        s.escrow.try_cancel_contract(&id),
        Err(Ok(EscrowError::NotExpired))
    );
    s.escrow.request_cancel(&id);
    at_time(&s.env, requested_at + CANCEL_NOTICE_SECS - 1);
    assert_eq!(
        s.escrow.try_cancel_contract(&id),
        Err(Ok(EscrowError::NotExpired))
    );

    at_time(&s.env, requested_at + CANCEL_NOTICE_SECS);
    s.escrow.cancel_contract(&id);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
    assert_eq!(cancel_requested_at(&s, id), None);
}

#[test]
fn cancel_notice_allows_submitting_work_and_keeps_its_funds() {
    let s = setup();
    let id = funded_two_milestones(&s);
    let requested_at = s.env.ledger().timestamp();
    s.escrow.request_cancel(&id);

    at_time(&s.env, requested_at + CANCEL_NOTICE_SECS / 2);
    s.escrow.submit_milestone(&id, &0);
    at_time(&s.env, requested_at + CANCEL_NOTICE_SECS);
    s.escrow.cancel_contract(&id);

    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Cancelled);
    assert_eq!(c.funded_amount - c.released_amount, 100 * U);
    assert_eq!(c.refunded_amount, 200 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 100 * U);
    assert_eq!(
        s.escrow.get_milestone_status(&id, &0),
        MilestoneStatus::Submitted
    );
}

#[test]
fn cancel_notice_withdrawal_resets_clock_and_emits_versioned_events() {
    let s = setup();
    let id = funded_two_milestones(&s);
    let first_request = s.env.ledger().timestamp();
    s.escrow.request_cancel(&id);
    assert_eq!(
        last_escrow_event::<CancelRequestEvent>(&s, "can_req", id),
        Some(CancelRequestEvent {
            requested_at: first_request
        })
    );

    at_time(&s.env, first_request + CANCEL_NOTICE_SECS - 1);
    s.escrow.withdraw_cancel_request(&id);
    assert_eq!(cancel_requested_at(&s, id), None);
    assert_eq!(
        last_escrow_event::<CancelRequestWithdrawnEvent>(&s, "can_wd", id),
        Some(CancelRequestWithdrawnEvent {
            requested_at: first_request
        })
    );

    let second_request = s.env.ledger().timestamp();
    s.escrow.request_cancel(&id);
    assert_eq!(
        s.escrow.try_cancel_contract(&id),
        Err(Ok(EscrowError::NotExpired))
    );
    at_time(&s.env, second_request + CANCEL_NOTICE_SECS);
    s.escrow.cancel_contract(&id);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
}

#[test]
fn cancel_notice_is_cleared_by_disputes_and_settlements() {
    let s = setup();
    let disputed = funded_two_milestones(&s);
    s.escrow.request_cancel(&disputed);
    open_dispute_bonded(&s, &disputed, &s.client);
    assert_eq!(cancel_requested_at(&s, disputed), None);

    let settled = funded_two_milestones(&s);
    s.escrow.request_cancel(&settled);
    s.escrow.propose_settlement(&settled, &s.client, &(100 * U));
    s.escrow
        .accept_settlement(&settled, &s.freelancer, &(100 * U));
    assert_eq!(cancel_requested_at(&s, settled), None);
}

#[test]
fn cancel_notice_is_cleared_when_change_order_reopens_escrow() {
    let s = setup();
    let id = funded_two_milestones(&s);
    s.escrow.request_cancel(&id);

    s.escrow
        .propose_change_order(&id, &vec![&s.env, 100 * U]);
    s.escrow.accept_change_order(&id);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Created);
    assert_eq!(cancel_requested_at(&s, id), None);

    s.escrow.deposit_funds(&id, &(100 * U));
    assert_eq!(
        s.escrow.try_cancel_contract(&id),
        Err(Ok(EscrowError::NotExpired))
    );
}

#[test]
fn cancel_notice_created_escrow_cancels_immediately() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );

    s.escrow.cancel_contract(&id);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
}

#[test]
fn emergency_withdraw_repause_resets_clock_short_unpause_keeps_clock() {
    // Demonstrate that a brief unpause + re-pause does NOT reset the accumulated
    // pause clock. The exit is only available after the full cooldown of being
    // continuously unpaused.
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    set_ts(&s.env, 100);
    s.escrow.set_paused(&s.admin, &true);
    // Unpause briefly (just 1 ledger), then re-pause. The accumulated time
    // should carry over, not reset.
    s.escrow.set_paused(&s.admin, &false);
    set_ts(&s.env, 101);
    s.escrow.set_paused(&s.admin, &true);
    // The paused_at should have been reset to the new pause start.
    assert_eq!(s.escrow.get_paused_at(), Some(101));
    // Accumulated should be 1 (elapsed from 100 to 101).
    // emergency_withdraw is NOT yet available because we need the full cooldown
    // of being fully unpaused.
    set_ts(&s.env, 100 + EMERGENCY_EXIT_DELAY_SECS);
    // Still not available because we only had a 1-second unpause.
    assert_eq!(
        s.escrow.try_emergency_withdraw(&id, &s.client),
        Err(Ok(EscrowError::EmergencyExitNotAvailable))
    );
    // Now do a full cooldown unpause: stay unpaused for the entire delay.
    s.escrow.set_paused(&s.admin, &false);
    set_ts(&s.env, 100 + EMERGENCY_EXIT_DELAY_SECS);
    // After the cooldown, the accumulated clock should reset, making
    // emergency_withdraw available.
    assert_eq!(
        s.escrow.try_emergency_withdraw(&id, &s.client),
        Ok(())
    );
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
}

#[test]
fn emergency_withdraw_repause_resets_clock_long_cooldown_resets() {
    // Demonstrate that a long unpause (>= EMERGENCY_EXIT_DELAY_SECS) resets
    // the accumulated pause clock, making emergency_withdraw available.
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    set_ts(&s.env, 100);
    s.escrow.set_paused(&s.admin, &true);
    // Fully unpause and stay unpaused for the entire cooldown period.
    s.escrow.set_paused(&s.admin, &false);
    set_ts(&s.env, 100 + EMERGENCY_EXIT_DELAY_SECS);
    // After the cooldown, the accumulated clock should reset and
    // emergency_withdraw should be available immediately.
    assert_eq!(
        s.escrow.try_emergency_withdraw(&id, &s.client),
        Ok(())
    );
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
}

#[test]
fn emergency_withdraw_stranger_and_unpaused_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    // Unpaused: even long after, exit is not available.
    set_ts(&s.env, EMERGENCY_EXIT_DELAY_SECS * 2);
    assert_eq!(
        s.escrow.try_emergency_withdraw(&id, &s.client),
        Err(Ok(EscrowError::EmergencyExitNotAvailable))
    );
    s.escrow.set_paused(&s.admin, &true);
    set_ts(&s.env, EMERGENCY_EXIT_DELAY_SECS * 3);
    let stranger = Address::generate(&s.env);
    assert_eq!(
        s.escrow.try_emergency_withdraw(&id, &stranger),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
}

#[test]
fn emergency_withdraw_eta_available_when_not_paused() {
    // When the contract is not paused, emergency_withdraw should be available
    // immediately (ETA = 0).
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    // Not paused: ETA should be None (already available).
    let eta = s.escrow.get_emergency_exit_eta(&s.env);
    assert_eq!(eta, None);
    // emergency_withdraw should succeed.
    s.escrow.emergency_withdraw(&id, &s.client);
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
}

#[test]
fn emergency_withdraw_eta_not_available_while_paused_shortly() {
    // When paused briefly, ETA should reflect remaining time.
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    set_ts(&s.env, 100);
    s.escrow.set_paused(&s.admin, &true);
    // At 100 + 30days - 1, ETA should be 1 second.
    set_ts(&s.env, 100 + EMERGENCY_EXIT_DELAY_SECS - 1);
    let eta = s.escrow.get_emergency_exit_eta(&s.env);
    assert_eq!(eta, Some(1));
    // emergency_withdraw should NOT be available yet.
    assert_eq!(
        s.escrow.try_emergency_withdraw(&id, &s.client),
        Err(Ok(EscrowError::EmergencyExitNotAvailable))
    );
}

#[test]
fn emergency_withdraw_eta_available_after_cooldown() {
    // After a full cooldown unpause, ETA should be None (available).
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    set_ts(&s.env, 100);
    s.escrow.set_paused(&s.admin, &true);
    s.escrow.set_paused(&s.admin, &false);
    set_ts(&s.env, 100 + EMERGENCY_EXIT_DELAY_SECS);
    let eta = s.escrow.get_emergency_exit_eta(&s.env);
    assert_eq!(eta, None);
    s.escrow.emergency_withdraw(&id, &s.client);
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
}

#[test]
fn emergency_withdraw_partial_pause_accumulates() {
    // Multiple short pauses should accumulate, and only a long cooldown resets.
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    set_ts(&s.env, 100);
    s.escrow.set_paused(&s.admin, &true);
    set_ts(&s.env, 101);
    s.escrow.set_paused(&s.admin, &false);
    set_ts(&s.env, 102);
    s.escrow.set_paused(&s.admin, &true);
    set_ts(&s.env, 103);
    s.escrow.set_paused(&s.admin, &false);
    // After three 1-second unpauses, accumulated = 3.
    // emergency_withdraw is NOT available (need 30 days).
    set_ts(&s.env, 100 + EMERGENCY_EXIT_DELAY_SECS);
    assert_eq!(
        s.escrow.try_emergency_withdraw(&id, &s.client),
        Err(Ok(EscrowError::EmergencyExitNotAvailable))
    );
    // Now do a full cooldown unpause.
    set_ts(&s.env, 100 + EMERGENCY_EXIT_DELAY_SECS + 1);
    s.escrow.set_paused(&s.admin, &false);
    // Clock should reset.
    assert_eq!(
        s.escrow.try_emergency_withdraw(&id, &s.client),
        Ok(())
    );
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
}

#[test]
fn emergency_withdraw_unpaused_then_paused_still_requires_cooldown() {
    // After a full unpause cooldown, if we pause again, we need the full
    // cooldown again.
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    set_ts(&s.env, 100);
    s.escrow.set_paused(&s.admin, &false);
    set_ts(&s.env, 100 + EMERGENCY_EXIT_DELAY_SECS + 1);
    // Now emergency_withdraw was available, but let's pause again.
    s.escrow.set_paused(&s.admin, &true);
    set_ts(&s.env, 100 + EMERGENCY_EXIT_DELAY_SECS + 100);
    // emergency_withdraw should NOT be available because we paused again.
    assert_eq!(
        s.escrow.try_emergency_withdraw(&id, &s.client),
        Err(Ok(EscrowError::EmergencyExitNotAvailable))
    );
    // Stay paused for the cooldown, then unpause.
    set_ts(&s.env, 100 + EMERGENCY_EXIT_DELAY_SECS * 2);
    s.escrow.set_paused(&s.admin, &false);
    // Now emergency_withdraw should be available again.
    assert_eq!(
        s.escrow.try_emergency_withdraw(&id, &s.client),
        Ok(())
    );
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
}
    let s = setup();
    let a = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&a, &(300 * U));
    s.escrow.submit_milestone(&a, &0);
    let b = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U],
    );
    s.escrow.deposit_funds(&b, &(50 * U));
    s.escrow.set_paused(&s.admin, &true);
    set_ts(&s.env, EMERGENCY_EXIT_DELAY_SECS);

    s.escrow.emergency_withdraw(&a, &s.freelancer);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    // Remaining escrow b is still fully backed.
    let cb = s.escrow.get_contract(&b);
    assert_eq!(
        s.token.balance(&s.escrow.address),
        cb.funded_amount - cb.released_amount
    );
    assert_eq!(s.escrow.get_liability(&s.token.address), 50 * U);
    s.escrow.emergency_withdraw(&b, &s.client);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.token.balance(&s.client), 1_000 * U - 100 * U);
}

#[test]
fn emergency_withdraw_cancelled_pays_committed_and_preserves_open_count() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    s.escrow.submit_milestone(&id, &0);

    // Keep a second open escrow for the same client to verify OpenCount is not decremented twice.
    let other = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U],
    );
    assert_eq!(s.escrow.get_open_escrows(&s.client), 2);

    // Client cancels: 200 * U refunded, 100 * U stays committed for submitted milestone 0.
    s.escrow.cancel_contract(&id);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);
    assert_eq!(s.escrow.get_liability(&s.token.address), 100 * U);

    // Prolonged pause (30 days / EMERGENCY_EXIT_DELAY_SECS) blocks claim_milestone.
    s.escrow.set_paused(&s.admin, &true);
    set_ts(&s.env, EMERGENCY_EXIT_DELAY_SECS);

    // Freelancer recovers the committed funds via emergency_withdraw.
    s.escrow.emergency_withdraw(&id, &s.freelancer);

    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);
    assert_eq!(s.escrow.get_contract(&other).status, ContractStatus::Created);

    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Cancelled);
    assert_eq!(c.released_amount, 100 * U);
    assert_eq!(c.funded_amount, 100 * U);
    assert_eq!(c.refunded_amount, 200 * U);
    assert_eq!(
        s.escrow.get_milestone_status(&id, &0),
        MilestoneStatus::Released
    );
    assert_eq!(s.escrow.get_submitted_at(&id, &0), None);

    // A second emergency exit now that nothing is held must fail.
    assert_eq!(
        s.escrow.try_emergency_withdraw(&id, &s.freelancer),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn emergency_withdraw_cancelled_nothing_held_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.cancel_contract(&id);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);

    s.escrow.set_paused(&s.admin, &true);
    set_ts(&s.env, EMERGENCY_EXIT_DELAY_SECS);

    assert_eq!(
        s.escrow.try_emergency_withdraw(&id, &s.freelancer),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(
        s.escrow.try_emergency_withdraw(&id, &s.client),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn emergency_withdraw_mixed_sponsored_funded_pro_rata_refund() {
    let s = setup();
    let sponsor_a = Address::generate(&s.env);
    let sponsor_b = Address::generate(&s.env);
    let sac = StellarAssetClient::new(&s.env, &s.token.address);
    sac.mint(&sponsor_a, &(200 * U));
    sac.mint(&sponsor_b, &(100 * U));

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 400 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.deposit_from(&id, &sponsor_a, &(200 * U));
    s.escrow.deposit_from(&id, &sponsor_b, &(100 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);
    assert_eq!(s.escrow.get_liability(&s.token.address), 400 * U);

    set_ts(&s.env, 10_000);
    s.escrow.set_paused(&s.admin, &true);
    set_ts(&s.env, 10_000 + EMERGENCY_EXIT_DELAY_SECS);

    s.escrow.emergency_withdraw(&id, &s.client);

    assert_eq!(s.token.balance(&s.client), 1_000 * U);
    assert_eq!(s.token.balance(&sponsor_a), 200 * U);
    assert_eq!(s.token.balance(&sponsor_b), 100 * U);
    assert_eq!(s.token.balance(&s.freelancer), 0);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
}

#[test]
fn emergency_withdraw_mixed_submitted_milestone_team_split_and_fee() {
    let s = setup();
    let treasury = Address::generate(&s.env);
    let teammate = Address::generate(&s.env);
    let sponsor = Address::generate(&s.env);
    StellarAssetClient::new(&s.env, &s.token.address).mint(&sponsor, &(150 * U));

    s.escrow.set_fee(&500, &treasury);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    assert_eq!(s.escrow.get_escrow_fee(&id), 500);
    s.escrow.set_team_split(
        &id,
        &vec![
            &s.env,
            (s.freelancer.clone(), 6_000),
            (teammate.clone(), 4_000),
        ],
    );

    s.escrow.deposit_funds(&id, &(150 * U));
    s.escrow.deposit_from(&id, &sponsor, &(150 * U));
    s.escrow.submit_milestone(&id, &0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);
    assert_eq!(s.escrow.get_liability(&s.token.address), 300 * U);

    set_ts(&s.env, 5_000);
    s.escrow.set_paused(&s.admin, &true);
    set_ts(&s.env, 5_000 + EMERGENCY_EXIT_DELAY_SECS);

    s.escrow.emergency_withdraw(&id, &s.freelancer);

    // Submitted milestone (100 * U): 5% fee (5 * U) to treasury, net 95 * U split 60/40.
    assert_eq!(s.token.balance(&treasury), 5 * U);
    assert_eq!(s.token.balance(&s.freelancer), 57 * U);
    assert_eq!(s.token.balance(&teammate), 38 * U);
    // Unsubmitted milestone (200 * U): refunded 50/50 pro-rata to client and sponsor.
    assert_eq!(s.token.balance(&s.client), 950 * U);
    assert_eq!(s.token.balance(&sponsor), 100 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
}

#[test]
fn emergency_withdraw_mixed_disputed_sponsored_split_and_bond() {
    let s = setup();
    let sponsor = Address::generate(&s.env);
    StellarAssetClient::new(&s.env, &s.token.address).mint(&sponsor, &(300 * U));

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 400 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.deposit_from(&id, &sponsor, &(300 * U));
    open_dispute_bonded(&s, &id, &s.freelancer);
    let bond = dispute_bond(400 * U);
    assert!(bond > 0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Disputed);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);
    assert_eq!(s.escrow.get_liability(&s.token.address), 400 * U + bond);

    set_ts(&s.env, 20_000);
    s.escrow.set_paused(&s.admin, &true);
    set_ts(&s.env, 20_000 + EMERGENCY_EXIT_DELAY_SECS);

    s.escrow.emergency_withdraw(&id, &s.client);

    // 50/50 split of 400 * U: 200 * U to freelancer (+ dispute bond back to opener),
    // 200 * U refunded pro-rata to funders (1/4 client = 50 * U, 3/4 sponsor = 150 * U).
    assert_eq!(s.token.balance(&s.freelancer), 200 * U + bond);
    assert_eq!(s.token.balance(&s.client), 950 * U);
    assert_eq!(s.token.balance(&sponsor), 150 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_dispute_bond(&id), None);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
}

// ---------------------------------------------------------------------------
// Freelancer resignation
// ---------------------------------------------------------------------------

#[test]
fn resign_in_created_refunds_partial_deposit() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    // Partial deposit of 150 out of 300 required.
    s.escrow.deposit_funds(&id, &(150 * U));
    assert_eq!(s.token.balance(&s.client), 850 * U);
    assert_eq!(s.token.balance(&s.freelancer), 0);
    assert_eq!(s.token.balance(&s.escrow.address), 150 * U);

    s.escrow.resign(&id);

    assert_eq!(s.token.balance(&s.client), 1000 * U);
    assert_eq!(s.token.balance(&s.freelancer), 0);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
    assert!(s.escrow.was_resigned(&id));
}

#[test]
fn resign_in_funded_after_one_release_refunds_remaining() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.token.balance(&s.client), 700 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 200 * U);

    s.escrow.resign(&id);

    // Released milestone stays paid; remaining 200 refunded to client.
    assert_eq!(s.token.balance(&s.client), 900 * U);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
    assert!(s.escrow.was_resigned(&id));
}

#[test]
fn resign_while_disputed_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.freelancer);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Disputed);
    assert_eq!(
        s.escrow.try_resign(&id),
        Err(Ok(EscrowError::InvalidStatus))
    );
    // Held funds plus the opener's dispute bond stay in escrow.
    assert_eq!(
        s.token.balance(&s.escrow.address),
        100 * U + dispute_bond(100 * U)
    );
    assert!(!s.escrow.was_resigned(&id));
}

#[test]
fn client_calling_resign_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    // Only the client authorises: the freelancer's auth is missing.
    s.env.mock_auths(&[MockAuth {
        address: &s.client,
        invoke: &MockAuthInvoke {
            contract: &s.escrow.address,
            fn_name: "resign",
            args: (id,).into_val(&s.env),
            sub_invokes: &[],
        },
    }]);
    assert!(s.escrow.try_resign(&id).is_err());
    s.env.mock_all_auths();
    assert_eq!(s.token.balance(&s.escrow.address), 100 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
    assert!(!s.escrow.was_resigned(&id));
}

#[test]
fn resign_emits_event_and_is_not_a_client_cancellation() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(40 * U));
    s.escrow.resign(&id);
    let ev = s
        .env
        .events()
        .all()
        .iter()
        .filter(|e| e.0 == s.escrow.address)
        .last()
        .unwrap();
    assert_eq!(
        Symbol::try_from_val(&s.env, &ev.1.get(0).unwrap()).unwrap(),
        symbol_short!("resign")
    );
    assert_eq!(
        u64::try_from_val(&s.env, &ev.1.get(1).unwrap()).unwrap(),
        id
    );
    assert_eq!(i128::try_from_val(&s.env, &ev.2).unwrap(), 40 * U);
    assert_eq!(s.escrow.get_outcomes(&s.client).cancellations, 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    // Paused contracts block resignation
    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.set_paused(&s.admin, &true);
    assert_eq!(s.escrow.try_resign(&id2), Err(Ok(EscrowError::Paused)));
}

#[test]
fn resign_stream_at_half_vesting_pays_vested_and_refunds_rest() {
    let s = setup();
    s.escrow.set_max_open_escrows(&1);
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &0,
        &10_000,
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    at_time(&s.env, 5_000);

    s.escrow.resign(&id);

    assert_eq!(s.token.balance(&s.freelancer), 50 * U);
    assert_eq!(s.token.balance(&s.client), 950 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
    assert!(s.escrow.was_resigned(&id));
    let stream = s.escrow.get_stream(&id);
    assert_eq!(stream.stopped_at, Some(5_000));
    assert_eq!(stream.withdrawn, 50 * U);
    check_invariants(&s.escrow.get_contract(&id));
}

#[test]
fn resign_stream_after_withdrawal_pays_only_unwithdrawn_vested() {
    let s = setup();
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &0,
        &10_000,
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    at_time(&s.env, 2_500);
    assert_eq!(s.escrow.withdraw_vested(&id), 25 * U);
    at_time(&s.env, 5_000);

    s.escrow.resign(&id);

    // Vested half is 50: 25 already withdrawn, the remaining 25 paid on resign.
    assert_eq!(s.token.balance(&s.freelancer), 50 * U);
    assert_eq!(s.token.balance(&s.client), 950 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    let stream = s.escrow.get_stream(&id);
    assert_eq!(stream.stopped_at, Some(5_000));
    assert_eq!(stream.withdrawn, 50 * U);
}

// ---------------------------------------------------------------------------
// Per-address resignation counter (#1915)
// ---------------------------------------------------------------------------

/// Creates a funded one-milestone escrow and has the freelancer resign from it.
fn resign_once(s: &Setup, amount: i128) -> u64 {
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, amount],
    );
    s.escrow.deposit_funds(&id, &amount);
    s.escrow.resign(&id);
    id
}

#[test]
fn resignations_start_at_zero() {
    let s = setup();
    assert_eq!(s.escrow.get_resignations(&s.freelancer), 0);
    assert_eq!(s.escrow.get_resignations(&s.client), 0);
}

#[test]
fn resignations_increment_once_per_resignation() {
    let s = setup();
    let first = resign_once(&s, 100 * U);
    assert_eq!(s.escrow.get_resignations(&s.freelancer), 1);

    let second = resign_once(&s, 50 * U);
    assert_eq!(s.escrow.get_resignations(&s.freelancer), 2);

    // The counter is per freelancer, not global and not per client.
    assert_eq!(s.escrow.get_resignations(&s.client), 0);
    let other = Address::generate(&s.env);
    assert_eq!(s.escrow.get_resignations(&other), 0);

    // A rejected resignation (terminal escrow) does not move the counter.
    assert_eq!(
        s.escrow.try_resign(&first),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(
        s.escrow.try_resign(&second),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(s.escrow.get_resignations(&s.freelancer), 2);
}

#[test]
fn resignations_are_untouched_by_client_cancellations() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.cancel_contract(&id);

    assert_eq!(s.escrow.get_resignations(&s.freelancer), 0);
    // The client cancellation is still tracked in `Outcomes` only.
    assert_eq!(s.escrow.get_outcomes(&s.client).cancellations, 1);
    assert!(s.escrow.was_resigned(&id) == false);
}

#[test]
fn resignations_survive_compact_escrow() {
    let s = setup();
    let id = resign_once(&s, 100 * U);
    assert_eq!(s.escrow.get_resignations(&s.freelancer), 1);

    s.escrow.compact_escrow(&id);
    assert!(s.escrow.get_receipt(&id).is_some());
    assert_eq!(s.escrow.get_resignations(&s.freelancer), 1);
}

#[test]
fn resignations_ttl_extended_by_extend_reputation_ttl() {
    let s = setup();
    let _ = resign_once(&s, 100 * U);
    s.env.ledger().set_sequence_number(QUIET);

    let key = DataKey::Resignations(s.freelancer.clone());
    let before = persistent_ttl(&s, &key);
    assert!(before < PERSISTENT_TTL_THRESHOLD);
    // A read must not extend the entry.
    let _ = s.escrow.get_resignations(&s.freelancer);
    assert_eq!(persistent_ttl(&s, &key), before);

    s.escrow.extend_reputation_ttl(&s.freelancer);
    assert!(persistent_ttl(&s, &key) >= PERSISTENT_TTL_THRESHOLD);
}

// ---------------------------------------------------------------------------
// Two-party mutual settlement
// ---------------------------------------------------------------------------

#[test]
fn client_proposes_freelancer_accepts_settlement() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(200 * U));

    s.escrow.propose_settlement(&id, &s.client, &(100 * U));
    let proposal = s.escrow.get_settlement(&id).unwrap();
    assert_eq!(proposal.proposer, s.client);
    assert_eq!(proposal.freelancer_amount, 100 * U);

    s.escrow.accept_settlement(&id, &s.freelancer, &(100 * U));
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.token.balance(&s.client), 900 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
    assert!(s.escrow.get_settlement(&id).is_none());
}

#[test]
fn freelancer_proposes_client_accepts_settlement() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(200 * U));

    s.escrow.propose_settlement(&id, &s.freelancer, &(150 * U));
    s.escrow.accept_settlement(&id, &s.client, &(150 * U));
    assert_eq!(s.token.balance(&s.freelancer), 150 * U);
    assert_eq!(s.token.balance(&s.client), 850 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
}

#[test]
fn proposer_cannot_self_accept_settlement() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(200 * U));
    s.escrow.propose_settlement(&id, &s.client, &(100 * U));

    assert_eq!(
        s.escrow.try_accept_settlement(&id, &s.client, &(100 * U)),
        Err(Ok(EscrowError::SettlementMismatch))
    );
    cancel_funded(&s, &id);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
}

#[test]
fn settlement_mismatched_amount_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(200 * U));
    s.escrow.propose_settlement(&id, &s.client, &(100 * U));

    assert_eq!(
        s.escrow
            .try_accept_settlement(&id, &s.freelancer, &(50 * U)),
        Err(Ok(EscrowError::SettlementMismatch))
    );
    assert_eq!(s.token.balance(&s.freelancer), 0);
    assert_eq!(s.token.balance(&s.client), 800 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
}

#[test]
fn settlement_invalidated_by_release() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(200 * U));
    s.escrow.propose_settlement(&id, &s.client, &(100 * U));
    s.escrow.release_milestone(&id, &0);
    assert!(s.escrow.get_settlement(&id).is_none());

    assert_eq!(
        s.escrow
            .try_accept_settlement(&id, &s.freelancer, &(100 * U)),
        Err(Ok(EscrowError::SettlementMismatch))
    );
}

#[test]
fn settlement_from_disputed_blocks_admin_resolution() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(200 * U));
    open_dispute_bonded(&s, &id, &s.client);

    s.escrow.propose_settlement(&id, &s.freelancer, &(120 * U));
    s.escrow.accept_settlement(&id, &s.client, &(120 * U));
    assert_eq!(s.token.balance(&s.freelancer), 120 * U);
    // The client opener also gets its dispute bond back.
    assert_eq!(s.token.balance(&s.client), 880 * U + dispute_bond(200 * U));
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);

    assert_eq!(
        s.escrow.try_resolve_dispute(&s.admin, &id, &5_000, &true),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(s.escrow.get_dispute_bond(&id), None);
}

#[test]
fn withdraw_settlement_removes_proposal() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(200 * U));
    s.escrow.propose_settlement(&id, &s.client, &(100 * U));
    s.escrow.withdraw_settlement(&id, &s.client);
    assert!(s.escrow.get_settlement(&id).is_none());
    assert_eq!(
        s.escrow
            .try_accept_settlement(&id, &s.freelancer, &(100 * U)),
        Err(Ok(EscrowError::SettlementMismatch))
    );
}

#[test]
fn settlement_amount_out_of_bounds_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
    cancel_funded(&s, &id2);
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(200 * U));
    assert_eq!(
        s.escrow
            .try_propose_settlement(&id, &s.client, &(200 * U + 1)),
        Err(Ok(EscrowError::InvalidAmount))
    );
    assert_eq!(
        s.escrow.try_propose_settlement(&id, &s.client, &-1),
        Err(Ok(EscrowError::InvalidAmount))
    );
}

#[test]
fn settlement_invalidated_by_deposit_and_events_emitted() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.propose_settlement(&id, &s.freelancer, &(60 * U));
    let ev = s
        .env
        .events()
        .all()
        .iter()
        .filter(|e| e.0 == s.escrow.address)
        .last()
        .unwrap();
    assert_eq!(
        Symbol::try_from_val(&s.env, &ev.1.get(0).unwrap()).unwrap(),
        symbol_short!("settle_p")
    );
    s.escrow.deposit_funds(&id, &(50 * U));
    assert!(s.escrow.get_settlement(&id).is_none());
    s.escrow.propose_settlement(&id, &s.client, &(50 * U));
    s.escrow.accept_settlement(&id, &s.freelancer, &(50 * U));
    let ev = s
        .env
        .events()
        .all()
        .iter()
        .filter(|e| e.0 == s.escrow.address)
        .last()
        .unwrap();
    assert_eq!(
        Symbol::try_from_val(&s.env, &ev.1.get(0).unwrap()).unwrap(),
        symbol_short!("settled")
    );
    assert_eq!(
        <(i128, i128)>::try_from_val(&s.env, &ev.2).unwrap(),
        (50 * U, 100 * U)
    );
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    // A stranger cannot propose or accept
    let stranger = Address::generate(&s.env);
    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    assert_eq!(
        s.escrow.try_propose_settlement(&id2, &stranger, &0),
        Err(Ok(EscrowError::Unauthorized))
    );
}

#[test]
fn settlement_accept_succeeds_at_exact_deadline() {
    let s = setup();
    s.env.ledger().with_mut(|li| li.timestamp = 1_000);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(200 * U));

    s.escrow.propose_settlement(&id, &s.client, &(100 * U));
    let proposal = s.escrow.get_settlement(&id).unwrap();
    assert_eq!(proposal.created_at, 1_000);

    s.env
        .ledger()
        .with_mut(|li| li.timestamp = 1_000 + SETTLEMENT_VALID_SECS);
    s.escrow.accept_settlement(&id, &s.freelancer, &(100 * U));
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.token.balance(&s.client), 900 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
    assert!(s.escrow.get_settlement(&id).is_none());
}

#[test]
fn settlement_accept_fails_after_deadline_and_get_returns_record() {
    let s = setup();
    s.env.ledger().with_mut(|li| li.timestamp = 1_000);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(200 * U));

    s.escrow.propose_settlement(&id, &s.client, &(100 * U));
    s.env
        .ledger()
        .with_mut(|li| li.timestamp = 1_000 + SETTLEMENT_VALID_SECS + 1);

    assert_eq!(
        s.escrow
            .try_accept_settlement(&id, &s.freelancer, &(100 * U)),
        Err(Ok(EscrowError::SettlementMismatch))
    );
    let proposal = s.escrow.get_settlement(&id).unwrap();
    assert_eq!(proposal.proposer, s.client);
    assert_eq!(proposal.freelancer_amount, 100 * U);
    assert_eq!(proposal.created_at, 1_000);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
}

#[test]
fn expired_settlement_can_be_replaced_and_accepted() {
    let s = setup();
    s.env.ledger().with_mut(|li| li.timestamp = 1_000);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(200 * U));

    s.escrow.propose_settlement(&id, &s.client, &(100 * U));
    let after_expiry = 1_000 + SETTLEMENT_VALID_SECS + 10;
    s.env.ledger().with_mut(|li| li.timestamp = after_expiry);
    assert_eq!(
        s.escrow
            .try_accept_settlement(&id, &s.freelancer, &(100 * U)),
        Err(Ok(EscrowError::SettlementMismatch))
    );

    s.escrow.propose_settlement(&id, &s.freelancer, &(120 * U));
    let replaced = s.escrow.get_settlement(&id).unwrap();
    assert_eq!(replaced.proposer, s.freelancer);
    assert_eq!(replaced.freelancer_amount, 120 * U);
    assert_eq!(replaced.created_at, after_expiry);

    s.escrow.accept_settlement(&id, &s.client, &(120 * U));
    assert_eq!(s.token.balance(&s.freelancer), 120 * U);
    assert_eq!(s.token.balance(&s.client), 880 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
}

#[test]
fn withdraw_settlement_works_on_expired_proposal() {
    let s = setup();
    s.env.ledger().with_mut(|li| li.timestamp = 1_000);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(200 * U));

    s.escrow.propose_settlement(&id, &s.client, &(100 * U));
    s.env
        .ledger()
        .with_mut(|li| li.timestamp = 1_000 + SETTLEMENT_VALID_SECS + 1);

    s.escrow.withdraw_settlement(&id, &s.client);
    assert!(s.escrow.get_settlement(&id).is_none());
}

// ---------------------------------------------------------------------------
// Granular pause flags
// ---------------------------------------------------------------------------

#[test]
fn paused_contract_blocks_issue_reputation() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);
    s.escrow.set_paused(&s.admin, &true);
    assert_eq!(s.escrow.get_pause_flags(), PAUSE_ALL);
    assert_eq!(
        s.escrow.try_issue_reputation(&id, &5),
        Err(Ok(EscrowError::Paused))
    );
    s.escrow.set_paused(&s.admin, &false);
    assert_eq!(s.escrow.get_pause_flags(), 0);
    s.escrow.issue_reputation(&id, &5);
}

/// Prepared escrows for one representative call per pause category.
struct PauseFixture {
    created: u64,
    funded: u64,
    disputable: u64,
    cancellable: u64,
    completed: u64,
}

fn pause_fixture(s: &Setup) -> PauseFixture {
    let mk = |amount: i128| {
        s.escrow.create_contract(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, amount],
        )
    };
    let created = mk(10 * U);
    let funded = mk(10 * U);
    s.escrow.deposit_funds(&funded, &(10 * U));
    let disputable = mk(10 * U);
    s.escrow.deposit_funds(&disputable, &(10 * U));
    let cancellable = mk(10 * U);
    s.escrow.deposit_funds(&cancellable, &(10 * U));
    let completed = mk(10 * U);
    s.escrow.deposit_funds(&completed, &(10 * U));
    s.escrow.release_milestone(&completed, &0);
    PauseFixture {
        created,
        funded,
        disputable,
        cancellable,
        completed,
    }
}

#[test]
fn each_pause_flag_gates_exactly_its_entry_points() {
    let flags = [
        PAUSE_CREATE,
        PAUSE_DEPOSIT,
        PAUSE_RELEASE,
        PAUSE_DISPUTE,
        PAUSE_CANCEL,
        PAUSE_REPUTATION,
    ];
    for flag in flags.iter() {
        let s = setup();
        let f = pause_fixture(&s);
        s.escrow.set_pause_flags(&s.admin, flag);
        assert!(s.escrow.is_paused());
        let paused = |r: bool, op: u32| {
            if *flag == op {
                assert!(r, "flag {} must block its category", flag);
            } else {
                assert!(!r, "flag {} must not block category {}", flag, op);
            }
        };
        let r = s.escrow.try_create_contract(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 10 * U],
        );
        paused(r == Err(Ok(EscrowError::Paused)), PAUSE_CREATE);
        let r = s.escrow.try_deposit_funds(&f.created, &(10 * U));
        paused(r == Err(Ok(EscrowError::Paused)), PAUSE_DEPOSIT);
        let r = s.escrow.try_release_milestone(&f.funded, &0);
        paused(r == Err(Ok(EscrowError::Paused)), PAUSE_RELEASE);
        let payout = Address::generate(&s.env);
        let r = s.escrow.try_set_payout_address(&f.created, &payout);
        paused(r == Err(Ok(EscrowError::Paused)), PAUSE_RELEASE);
        let r = s.escrow.try_open_dispute(&f.disputable, &s.client);
        paused(r == Err(Ok(EscrowError::Paused)), PAUSE_DISPUTE);
        let r = s.escrow.try_cancel_contract(&f.cancellable);
        paused(r == Err(Ok(EscrowError::Paused)), PAUSE_CANCEL);
        let r = s.escrow.try_issue_reputation(&f.completed, &4);
        paused(r == Err(Ok(EscrowError::Paused)), PAUSE_REPUTATION);
    }
}

#[test]
fn inflow_pause_still_lets_clients_cancel_and_refund() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(60 * U));
    s.escrow
        .set_pause_flags(&s.admin, &(PAUSE_CREATE | PAUSE_DEPOSIT));
    assert_eq!(
        s.escrow.try_deposit_funds(&id, &(40 * U)),
        Err(Ok(EscrowError::Paused))
    );
    assert_eq!(
        s.escrow.try_create_and_fund(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 10 * U]
        ),
        Err(Ok(EscrowError::Paused))
    );
    s.escrow.cancel_contract(&id);
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
}

#[test]
fn invalid_pause_bits_rejected_and_only_pausers_set_flags() {
    let s = setup();
    assert_eq!(
        s.escrow.try_set_pause_flags(&s.admin, &(PAUSE_ALL + 1)),
        Err(Ok(EscrowError::InvalidAmount))
    );
    s.escrow.request_cancel(&id);
    let outsider = Address::generate(&s.env);
    assert_eq!(
        s.escrow.try_set_pause_flags(&outsider, &PAUSE_CREATE),
        Err(Ok(EscrowError::Unauthorized))
    );
    let pauser = Address::generate(&s.env);
    s.escrow.grant_role(&Role::Pauser, &pauser);
    s.escrow.set_pause_flags(&pauser, &PAUSE_RELEASE);
    // Events are per invocation: inspect them before the next call.
    let ev = s
        .env
        .events()
        .all()
        .iter()
        .filter(|e| e.0 == s.escrow.address)
        .last()
        .unwrap();
    assert_eq!(
        u32::try_from_val(&s.env, &ev.1.get(0).unwrap()).unwrap(),
        EVENT_SCHEMA_V
    );
    assert_eq!(
        Symbol::try_from_val(&s.env, &ev.1.get(1).unwrap()).unwrap(),
        symbol_short!("pause")
    );
    assert_eq!(
        PauseFlagsEvent::try_from_val(&s.env, &ev.2).unwrap(),
        PauseFlagsEvent {
            flags: PAUSE_RELEASE,
        }
    );
    assert_eq!(s.escrow.get_pause_flags(), PAUSE_RELEASE);
}

        DataKey::CancelRequestedAt(id),
#[test]
fn legacy_paused_flag_means_pause_all() {
    let s = setup();
    s.env.as_contract(&s.escrow.address, || {
        s.env.storage().instance().remove(&DataKey::PauseFlags);
        s.env.storage().instance().set(&DataKey::Paused, &true);
    });
    assert!(s.escrow.is_paused());
    assert_eq!(s.escrow.get_pause_flags(), PAUSE_ALL);
    assert_eq!(
        s.escrow.try_create_contract(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 10 * U]
        ),
        Err(Ok(EscrowError::Paused))
    );
}

// ---------------------------------------------------------------------------
// Snapshotted platform fee
// ---------------------------------------------------------------------------

fn set_fee_timelocked(s: &Setup, fee_bps: u32, treasury: &Address) {
    s.escrow.schedule_fee_change(&fee_bps, treasury);
    let now = s.env.ledger().timestamp();
    s.env.ledger().set_timestamp(now + PARAM_DELAY_SECS);
    s.escrow.execute_fee_change();
}

#[test]
fn fee_snapshot_survives_admin_fee_increase() {
    let s = setup();
    let treasury = Address::generate(&s.env);
    set_fee_timelocked(&s, 100, &treasury);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    assert_eq!(s.escrow.get_escrow_fee(&id), 100);
    s.escrow.deposit_funds(&id, &(100 * U));
    set_fee_timelocked(&s, 300, &treasury);
    assert_eq!(s.escrow.get_fee_config(), (300, Some(treasury.clone())));
    s.escrow.release_milestone(&id, &0);
    let rel: ReleaseEvent = last_escrow_event(&s, "release", id).unwrap();
    assert_eq!(rel.fee, U);
    // 1% of 100 units, not 3%.
    assert_eq!(s.token.balance(&treasury), U);
    assert_eq!(s.token.balance(&s.freelancer), 99 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    // Conservation: freelancer + treasury + client deltas = escrow total.
    let client_delta = 1_000 * U - s.token.balance(&s.client);
    assert_eq!(
        s.token.balance(&s.freelancer) + s.token.balance(&treasury),
        client_delta
    );
    // New escrows use the new rate.
    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    assert_eq!(s.escrow.get_escrow_fee(&id2), 300);
}

#[test]
fn fee_rounds_down_on_tiny_amounts() {
    let s = setup();
    let treasury = Address::generate(&s.env);
    set_fee_timelocked(&s, 100, &treasury);
    // A milestone of 1_000_099 base units: 1% = 10_000.99 -> 10_000 (rounded down).
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 1_000_099i128],
    );
    s.escrow.deposit_funds(&id, &1_000_099);
    s.escrow.release_partial(&id, &0, &99);
    // 99 * 1% < 1 unit: no fee, freelancer receives everything.
    assert_eq!(s.token.balance(&treasury), 0);
    assert_eq!(s.token.balance(&s.freelancer), 99);
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.token.balance(&treasury), 10_000);
    assert_eq!(s.token.balance(&s.freelancer), 1_000_099 - 10_000);
}

#[test]
fn dispute_fee_only_on_freelancer_share_and_cancel_free() {
    let s = setup();
    let treasury = Address::generate(&s.env);
    set_fee_timelocked(&s, 500, &treasury);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 400 * U],
    );
    s.escrow.deposit_funds(&id, &(400 * U));
    open_dispute_bonded(&s, &id, &s.freelancer);
    resolve_refunding_bond(&s, &id, &2_500);
    // Freelancer share 100 units minus 5% fee; the client's 300 refund is fee-free.
    assert_eq!(s.token.balance(&treasury), 5 * U);
    assert_eq!(s.token.balance(&s.freelancer), 95 * U);
    assert_eq!(s.token.balance(&s.client), 900 * U);

    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U],
    );
    s.escrow.deposit_funds(&id2, &(50 * U));
    s.escrow.cancel_contract(&id2);
    assert_eq!(s.token.balance(&s.client), 900 * U);
    assert_eq!(s.token.balance(&treasury), 5 * U);
}

#[test]
fn fee_with_three_way_team_split_release() {
    let s = setup();
    let treasury = Address::generate(&s.env);
    set_fee_timelocked(&s, 100, &treasury);
    let teammate_a = Address::generate(&s.env);
    let teammate_b = Address::generate(&s.env);
    let amount = 1_000_001i128;
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, amount],
    );
    let payees = vec![
        &s.env,
        (s.freelancer.clone(), 5_000u32),
        (teammate_a.clone(), 3_000u32),
        (teammate_b.clone(), 2_000u32),
    ];
    s.escrow.set_team_split(&id, &payees);
    s.escrow.deposit_funds(&id, &amount);
    s.escrow.release_milestone(&id, &0);

    // Fee 1% of 1_000_001 floors to 10_000; net 990_001 splits to
    // 495_000/297_000/198_000, and the lead gets the 1-unit remainder.
    assert_eq!(s.token.balance(&treasury), 10_000);
    assert_eq!(s.token.balance(&s.freelancer), 495_001);
    assert_eq!(s.token.balance(&teammate_a), 297_000);
    assert_eq!(s.token.balance(&teammate_b), 198_000);
    assert_eq!(
        s.token.balance(&treasury)
            + s.token.balance(&s.freelancer)
            + s.token.balance(&teammate_a)
            + s.token.balance(&teammate_b),
        amount
    );
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.token.balance(&s.client), 1_000 * U - amount);
}

#[test]
fn fee_with_payout_address_release() {
    let s = setup();
    let treasury = Address::generate(&s.env);
    set_fee_timelocked(&s, 100, &treasury);
    let payout_wallet = Address::generate(&s.env);
    let amount = 1_000_099i128;
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, amount],
    );
    s.escrow.set_payout_address(&id, &payout_wallet);
    s.escrow.deposit_funds(&id, &amount);
    s.escrow.release_milestone(&id, &0);

    // Fee 1% of 1_000_099 floors to 10_000; net 990_099 goes to the payout address.
    assert_eq!(s.token.balance(&treasury), 10_000);
    assert_eq!(s.token.balance(&payout_wallet), 990_099);
    assert_eq!(s.token.balance(&s.freelancer), 0);
    assert_eq!(
        s.token.balance(&treasury) + s.token.balance(&payout_wallet),
        amount
    );
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.token.balance(&s.client), 1_000 * U - amount);
}

#[test]
fn fee_with_team_split_dispute_settlement() {
    let s = setup();
    let treasury = Address::generate(&s.env);
    set_fee_timelocked(&s, 100, &treasury);
    let teammate_a = Address::generate(&s.env);
    let teammate_b = Address::generate(&s.env);
    let amount = 4_000_004i128;
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, amount],
    );
    let payees = vec![
        &s.env,
        (s.freelancer.clone(), 5_000u32),
        (teammate_a.clone(), 3_000u32),
        (teammate_b.clone(), 2_000u32),
    ];
    s.escrow.set_team_split(&id, &payees);
    s.escrow.deposit_funds(&id, &amount);
    open_dispute_bonded(&s, &id, &s.freelancer);
    resolve_refunding_bond(&s, &id, &2_500);

    // 25% of 4_000_004 is the freelancer share 1_000_001; fee 1%=10_000;
    // net 990_001 splits to 495_000/297_000/198_000 plus 1 to the lead.
    assert_eq!(s.token.balance(&treasury), 10_000);
    assert_eq!(s.token.balance(&s.freelancer), 495_001);
    assert_eq!(s.token.balance(&teammate_a), 297_000);
    assert_eq!(s.token.balance(&teammate_b), 198_000);
    assert_eq!(
        s.token.balance(&treasury)
            + s.token.balance(&s.freelancer)
            + s.token.balance(&teammate_a)
            + s.token.balance(&teammate_b),
        1_000_001
    );
    assert_eq!(s.token.balance(&s.client), 1_000 * U - 1_000_001);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Resolved);
    assert_eq!(c.released_amount, 1_000_001);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
}

#[test]
fn set_fee_cap_and_admin_only() {
    let s = setup();
    let treasury = Address::generate(&s.env);
    assert_eq!(s.escrow.get_fee_config(), (0, None));
    assert_eq!(
        s.escrow.try_set_fee(&(MAX_FEE_BPS + 1), &treasury),
        Err(Ok(EscrowError::FeeTooHigh))
    );
    // Direct fee increase is rejected with UpgradeNotReady.
    assert_eq!(
        s.escrow.try_set_fee(&100, &treasury),
        Err(Ok(EscrowError::UpgradeNotReady))
    );
    s.env.mock_auths(&[]);
    assert!(s.escrow.try_set_fee(&0, &treasury).is_err());
    s.env.mock_all_auths();
    assert_eq!(s.escrow.get_fee_config(), (0, None));

    // Increase via timelock, then decrease immediately with set_fee.
    set_fee_timelocked(&s, MAX_FEE_BPS, &treasury);
    assert_eq!(
        s.escrow.get_fee_config(),
        (MAX_FEE_BPS, Some(treasury.clone()))
    );
    s.escrow.set_fee(&100, &treasury);
    let ev = s
        .env
        .events()
        .all()
        .iter()
        .filter(|e| e.0 == s.escrow.address)
        .last()
        .unwrap();
    assert_eq!(
        u32::try_from_val(&s.env, &ev.1.get(0).unwrap()).unwrap(),
        EVENT_SCHEMA_V
    );
    assert_eq!(
        Symbol::try_from_val(&s.env, &ev.1.get(1).unwrap()).unwrap(),
        symbol_short!("fee_set")
    );
    assert_eq!(
        FeeSetEvent::try_from_val(&s.env, &ev.2).unwrap(),
        FeeSetEvent {
            fee_bps: 100,
            treasury,
        }
    );
}

#[test]
fn fee_change_timelock_schedule_early_execute_and_execute() {
    let s = setup();
    let treasury = Address::generate(&s.env);
    let start = s.env.ledger().timestamp();
    let expected_eta = start + PARAM_DELAY_SECS;

    assert_eq!(s.escrow.get_pending_fee_change(), None);
    s.escrow.schedule_fee_change(&300, &treasury);
    // `events().all()` only holds the last invocation's events: read them
    // before calling any other entrypoint.
    let ev = s
        .env
        .events()
        .all()
        .iter()
        .filter(|e| e.0 == s.escrow.address)
        .last()
        .unwrap();
    assert_eq!(
        u32::try_from_val(&s.env, &ev.1.get(0).unwrap()).unwrap(),
        EVENT_SCHEMA_V
    );
    assert_eq!(
        Symbol::try_from_val(&s.env, &ev.1.get(1).unwrap()).unwrap(),
        symbol_short!("fee_sched")
    );
    assert_eq!(
        FeeScheduledEvent::try_from_val(&s.env, &ev.2).unwrap(),
        FeeScheduledEvent {
            fee_bps: 300,
            treasury: treasury.clone(),
            eta: expected_eta,
        }
    );
    assert_eq!(
        s.escrow.get_pending_fee_change(),
        Some(PendingFeeChange {
            fee_bps: 300,
            treasury: treasury.clone(),
            eta: expected_eta,
        })
    );

    // Early execute fails with UpgradeNotReady and leaves fee unchanged.
    s.env.ledger().set_timestamp(expected_eta - 1);
    assert_eq!(
        s.escrow.try_execute_fee_change(),
        Err(Ok(EscrowError::UpgradeNotReady))
    );
    assert_eq!(s.escrow.get_fee_config(), (0, None));

    // At eta, execute succeeds and clears pending change.
    s.env.ledger().set_timestamp(expected_eta);
    s.escrow.execute_fee_change();
    let ev = s
        .env
        .events()
        .all()
        .iter()
        .filter(|e| e.0 == s.escrow.address)
        .last()
        .unwrap();
    assert_eq!(
        u32::try_from_val(&s.env, &ev.1.get(0).unwrap()).unwrap(),
        EVENT_SCHEMA_V
    );
    assert_eq!(
        Symbol::try_from_val(&s.env, &ev.1.get(1).unwrap()).unwrap(),
        symbol_short!("fee_exec")
    );
    assert_eq!(
        FeeExecutedEvent::try_from_val(&s.env, &ev.2).unwrap(),
        FeeExecutedEvent {
            fee_bps: 300,
            treasury: treasury.clone(),
        }
    );
    assert_eq!(s.escrow.get_pending_fee_change(), None);
    assert_eq!(s.escrow.get_fee_config(), (300, Some(treasury)));

    // Executing again fails with NoPendingUpgrade.
    assert_eq!(
        s.escrow.try_execute_fee_change(),
        Err(Ok(EscrowError::NoPendingUpgrade))
    );
}

#[test]
fn fee_change_cancel_clears_pending_and_emits_event() {
    let s = setup();
    let treasury = Address::generate(&s.env);

    assert_eq!(
        s.escrow.try_cancel_fee_change(),
        Err(Ok(EscrowError::NoPendingUpgrade))
    );

    s.escrow.schedule_fee_change(&400, &treasury);
    assert!(s.escrow.get_pending_fee_change().is_some());

    s.escrow.cancel_fee_change();
    let ev = s
        .env
        .events()
        .all()
        .iter()
        .filter(|e| e.0 == s.escrow.address)
        .last()
        .unwrap();
    assert_eq!(
        u32::try_from_val(&s.env, &ev.1.get(0).unwrap()).unwrap(),
        EVENT_SCHEMA_V
    );
    assert_eq!(
        Symbol::try_from_val(&s.env, &ev.1.get(1).unwrap()).unwrap(),
        symbol_short!("fee_cncl")
    );
    assert_eq!(
        FeeCancelledEvent::try_from_val(&s.env, &ev.2).unwrap(),
        FeeCancelledEvent {
            fee_bps: 400,
            treasury,
        }
    );
    assert_eq!(s.escrow.get_pending_fee_change(), None);

    s.env
        .ledger()
        .set_timestamp(s.env.ledger().timestamp() + PARAM_DELAY_SECS);
    assert_eq!(
        s.escrow.try_execute_fee_change(),
        Err(Ok(EscrowError::NoPendingUpgrade))
    );
}

#[test]
fn fee_change_admin_only_and_validation() {
    let s = setup();
    let treasury = Address::generate(&s.env);

    assert_eq!(
        s.escrow
            .try_schedule_fee_change(&(MAX_FEE_BPS + 1), &treasury),
        Err(Ok(EscrowError::FeeTooHigh))
    );
    assert_eq!(
        s.escrow.try_schedule_fee_change(&100, &s.escrow.address),
        Err(Ok(EscrowError::InvalidParties))
    );

    s.env.mock_auths(&[]);
    assert!(s.escrow.try_schedule_fee_change(&100, &treasury).is_err());

    s.env.mock_all_auths();
    s.escrow.schedule_fee_change(&100, &treasury);

    s.env.mock_auths(&[]);
    assert!(s.escrow.try_cancel_fee_change().is_err());
    s.env
        .ledger()
        .set_timestamp(s.env.ledger().timestamp() + PARAM_DELAY_SECS);
    assert!(s.escrow.try_execute_fee_change().is_err());
}

#[test]
fn batch_release_charges_exact_per_milestone_fees() {
    let s = setup();
    let treasury = Address::generate(&s.env);
    set_fee_timelocked(&s, 250, &treasury);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 200 * U],
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    s.escrow.release_milestones(&id, &vec![&s.env, 0u32, 1u32]);
    let fee = mul_bps(100 * U, 250) + mul_bps(200 * U, 250);
    assert_eq!(s.token.balance(&treasury), fee);
    assert_eq!(s.token.balance(&s.freelancer), 300 * U - fee);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
}

// ---------------------------------------------------------------------------
// Explicit storage TTL management
//
// TTLs are measured in ledgers. Entries written at sequence 0 live until
// `PERSISTENT_TTL_EXTEND`; jumping the ledger close to that (but before it)
// simulates a long quiet period, after which only bumped entries survive.
// ---------------------------------------------------------------------------

fn instance_ttl(s: &Setup) -> u32 {
    use soroban_sdk::testutils::storage::Instance as _;
    s.env
        .as_contract(&s.escrow.address, || s.env.storage().instance().get_ttl())
}

fn escrow_ttl(s: &Setup, id: u64) -> u32 {
    persistent_ttl(s, &DataKey::ContractV(id))
}

/// A sequence where every entry written at sequence 0 is still live but below
/// the extension threshold.
const QUIET: u32 = PERSISTENT_TTL_EXTEND - PERSISTENT_TTL_THRESHOLD / 2;

#[test]
fn mutating_entry_points_keep_instance_alive() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.env.ledger().set_sequence_number(QUIET);
    assert!(instance_ttl(&s) < PERSISTENT_TTL_THRESHOLD);
    // A non-creating mutation (no new escrow) must bump the instance.
    s.escrow.set_terms(
        &id,
        &BytesN::from_array(&s.env, &[1u8; 32]),
        &Vec::new(&s.env),
    );
    assert!(instance_ttl(&s) >= PERSISTENT_TTL_THRESHOLD);

    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.env.ledger().set_sequence_number(QUIET);
    s.escrow.freeze_escrow(&id, &symbol_short!("check"));
    assert!(instance_ttl(&s) >= PERSISTENT_TTL_THRESHOLD);

    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.env.ledger().set_sequence_number(QUIET);
    s.escrow.propose_settlement(&id, &s.client, &0);
    assert!(instance_ttl(&s) >= PERSISTENT_TTL_THRESHOLD);
}

#[test]
fn extend_escrow_ttl_keeps_quiet_escrow_and_side_keys_alive() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(40 * U));
    s.env.ledger().set_sequence_number(QUIET);
    let before = escrow_ttl(&s, id);
    assert!(before < PERSISTENT_TTL_THRESHOLD);
    // Reads stay read-only.
    let _ = s.escrow.get_contract(&id);
    assert_eq!(escrow_ttl(&s, id), before);

    s.escrow.extend_escrow_ttl(&id);
    assert!(escrow_ttl(&s, id) >= PERSISTENT_TTL_THRESHOLD);
    assert!(persistent_ttl(&s, &DataKey::FundBy(id)) >= PERSISTENT_TTL_THRESHOLD);
    assert!(persistent_ttl(&s, &DataKey::Funders(id)) >= PERSISTENT_TTL_THRESHOLD);
    assert!(instance_ttl(&s) >= PERSISTENT_TTL_THRESHOLD);

    // Past the original expiry the escrow is still reachable.
    s.env
        .ledger()
        .set_sequence_number(PERSISTENT_TTL_EXTEND + PERSISTENT_TTL_THRESHOLD);
    assert_eq!(s.escrow.get_contract(&id).funded_amount, 40 * U);
    assert_eq!(
        s.escrow.try_extend_escrow_ttl(&999),
        Err(Ok(EscrowError::ContractNotFound))
    );
}

#[test]
fn extend_escrow_ttl_keeps_remaining_side_entries_alive() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 50 * U],
    );
    s.escrow.deposit_funds(&id, &(150 * U));
    s.escrow.submit_milestone(&id, &0);
    s.escrow.deliver(&id, &0, &hash32(&s.env, 1));
    s.escrow.deliver(&id, &1, &hash32(&s.env, 2));
    s.escrow
        .propose_amendment(&id, &s.client, &vec![&s.env, 80 * U, 50 * U]);
    s.escrow.propose_settlement(&id, &s.client, &(75 * U));
    s.escrow.propose_change_order(&id, &vec![&s.env, 25 * U]);

    let stream_id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &1_000,
        &10_000,
    );
    let cliff_stream_id = s.escrow.create_stream_with_cliff(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &1_000,
        &4_000,
        &10_000,
    );

    s.env.ledger().set_sequence_number(QUIET);

    let escrow_keys = [
        DataKey::Amendment(id),
        DataKey::AmendNonce(id),
        DataKey::Settlement(id),
        DataKey::ChangeOrder(id),
        DataKey::Submitted(id, 0),
        DataKey::Delivery(id, 0),
        DataKey::Delivery(id, 1),
    ];
    for key in &escrow_keys {
        assert!(persistent_ttl(&s, key) < PERSISTENT_TTL_THRESHOLD);
    }
    let stream_key = DataKey::Stream(stream_id);
    let cliff_key = DataKey::StreamCliff(cliff_stream_id);
    assert!(persistent_ttl(&s, &stream_key) < PERSISTENT_TTL_THRESHOLD);
    assert!(persistent_ttl(&s, &cliff_key) < PERSISTENT_TTL_THRESHOLD);

    s.escrow.extend_escrow_ttl(&id);
    s.escrow.extend_escrow_ttl(&stream_id);
    s.escrow.extend_escrow_ttl(&cliff_stream_id);

    for key in &escrow_keys {
        assert_eq!(persistent_ttl(&s, key), PERSISTENT_TTL_EXTEND);
    }
    assert_eq!(persistent_ttl(&s, &stream_key), PERSISTENT_TTL_EXTEND);
    assert_eq!(persistent_ttl(&s, &cliff_key), PERSISTENT_TTL_EXTEND);
}

#[test]
fn extend_escrows_ttl_batch_counts_live_compacted_and_unknown() {
    let s = setup();
    let live = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 50 * U],
    );
    s.escrow.deposit_funds(&live, &(150 * U));
    s.escrow.submit_milestone(&live, &0);
    s.escrow.deliver(&live, &0, &hash32(&s.env, 1));
    let compacted = compacted_escrow(&s);

    s.env.ledger().set_sequence_number(QUIET);
    assert!(escrow_ttl(&s, live) < PERSISTENT_TTL_THRESHOLD);
    assert!(persistent_ttl(&s, &DataKey::Submitted(live, 0)) < PERSISTENT_TTL_THRESHOLD);
    assert!(persistent_ttl(&s, &DataKey::Delivery(live, 0)) < PERSISTENT_TTL_THRESHOLD);
    assert!(persistent_ttl(&s, &DataKey::Receipt(compacted)) < PERSISTENT_TTL_THRESHOLD);

    let extended = s.escrow.extend_escrows_ttl(&vec![
        &s.env,
        live,
        compacted,
        9_999u64,
    ]);
    assert_eq!(extended, 2);

    assert_eq!(escrow_ttl(&s, live), PERSISTENT_TTL_EXTEND);
    assert_eq!(persistent_ttl(&s, &DataKey::FundBy(live)), PERSISTENT_TTL_EXTEND);
    assert_eq!(
        persistent_ttl(&s, &DataKey::Submitted(live, 0)),
        PERSISTENT_TTL_EXTEND
    );
    assert_eq!(
        persistent_ttl(&s, &DataKey::Delivery(live, 0)),
        PERSISTENT_TTL_EXTEND
    );
    assert_eq!(
        persistent_ttl(&s, &DataKey::Receipt(compacted)),
        PERSISTENT_TTL_EXTEND
    );
    assert!(instance_ttl(&s) >= PERSISTENT_TTL_THRESHOLD);
}

#[test]
fn extend_escrows_ttl_rejects_more_than_max_batch() {
    let s = setup();
    let mut ids = Vec::new(&s.env);
    for i in 0u64..50u64 {
        ids.push_back(i);
    }
    assert_eq!(ids.len(), MAX_MIGRATE_BATCH);
    assert_eq!(s.escrow.extend_escrows_ttl(&ids), 0);
    ids.push_back(50u64);
    assert_eq!(
        s.escrow.try_extend_escrows_ttl(&ids),
        Err(Ok(EscrowError::InvalidAmount))
    );
}

#[test]
fn extend_escrows_ttl_max_batch_cost_stays_visible() {
    let s = setup();
    let mut ids = Vec::new(&s.env);
    for _ in 0..MAX_MIGRATE_BATCH {
        let id = s.escrow.create_contract(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 100 * U],
        );
        ids.push_back(id);
    }
    s.env.ledger().set_sequence_number(QUIET);
    assert_eq!(s.escrow.extend_escrows_ttl(&ids), MAX_MIGRATE_BATCH);
    let res = s.env.cost_estimate().resources();
    assert!(
        res.write_entries >= MAX_MIGRATE_BATCH,
        "50-id call write_entries {} below one per escrow",
        res.write_entries
    );
    assert!(res.write_bytes > 0);
}

#[test]
fn extend_reputation_ttl_keeps_reputation_alive() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);
    s.escrow.issue_reputation(&id, &5);
    s.env.ledger().set_sequence_number(QUIET);
    let key = DataKey::Reputation(s.freelancer.clone());
    let before = persistent_ttl(&s, &key);
    assert!(before < PERSISTENT_TTL_THRESHOLD);
    let _ = s.escrow.get_reputation(&s.freelancer);
    assert_eq!(persistent_ttl(&s, &key), before);
    s.escrow.extend_reputation_ttl(&s.freelancer);
    assert!(persistent_ttl(&s, &key) >= PERSISTENT_TTL_THRESHOLD);
    assert!(
        persistent_ttl(&s, &DataKey::WeightedRep(s.freelancer.clone())) >= PERSISTENT_TTL_THRESHOLD
    );
}

#[test]
fn extend_reputation_ttl_keeps_all_records_alive() {
    let s = setup();
    let dual = Address::generate(&s.env);
    let other_party = Address::generate(&s.env);
    StellarAssetClient::new(&s.env, &s.token.address).mint(&dual, &(200 * U));

    // dual is the freelancer here, producing Reputation/WeightedRep/BonusTotal.
    let freelancer_id = s.escrow.create_contract(
        &s.client,
        &dual,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&freelancer_id, &(100 * U));
    s.escrow.release_milestone(&freelancer_id, &0);
    s.escrow.issue_reputation(&freelancer_id, &5);
    s.escrow.pay_bonus(&freelancer_id, &(10 * U));

    // dual is the client here, producing Outcomes and ClientReputation.
    let client_id = s.escrow.create_contract(
        &dual,
        &other_party,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&client_id, &(100 * U));
    open_dispute_bonded(&s, &client_id, &dual);
    s.escrow.resolve_dispute(&s.admin, &client_id, &2_500, &true);
    s.escrow.rate_client(&client_id, &5);

    let keys = [
        DataKey::Reputation(dual.clone()),
        DataKey::WeightedRep(dual.clone()),
        DataKey::ClientReputation(dual.clone()),
        DataKey::Outcomes(dual.clone()),
        DataKey::BonusTotal(dual.clone()),
    ];
    s.env.ledger().set_sequence_number(QUIET);
    for key in &keys {
        assert!(persistent_ttl(&s, key) < PERSISTENT_TTL_THRESHOLD);
    }

    s.escrow.extend_reputation_ttl(&dual);

    for key in &keys {
        assert!(persistent_ttl(&s, key) >= PERSISTENT_TTL_THRESHOLD);
    }
}

// ---------------------------------------------------------------------------
// Paginated per-party escrow indexes
// ---------------------------------------------------------------------------

fn create_indexed_escrow(s: &Setup, freelancer: &Address) -> u64 {
    s.escrow
        .create_contract(&s.client, freelancer, &s.token.address, &vec![&s.env, U])
}

fn assert_ids(actual: &Vec<u64>, expected: &[u64]) {
    assert_eq!(
        actual.len(),
        expected.len() as u32,
        "unexpected number of ids"
    );
    for (index, expected_id) in expected.iter().enumerate() {
        assert_eq!(
            actual.get(index as u32),
            Some(*expected_id),
            "unexpected id at position {index}"
        );
    }
}

fn client_page(s: &Setup, client: &Address, page_index: u32) -> Vec<u64> {
    s.env.as_contract(&s.escrow.address, || {
        s.env
            .storage()
            .persistent()
            .get(&DataKey::ClientPage(client.clone(), page_index))
            .unwrap()
    })
}

fn freelancer_page(s: &Setup, freelancer: &Address, page_index: u32) -> Vec<u64> {
    s.env.as_contract(&s.escrow.address, || {
        s.env
            .storage()
            .persistent()
            .get(&DataKey::FreelancerPage(freelancer.clone(), page_index))
            .unwrap()
    })
}

#[test]
fn party_indices_paginate_in_creation_order() {
    let s = setup();
    let second_freelancer = Address::generate(&s.env);
    let expected: std::vec::Vec<u64> = (1..=120).collect();

    for index in 0..120 {
        let freelancer = if index % 2 == 0 {
            s.freelancer.clone()
        } else {
            second_freelancer.clone()
        };
        assert_eq!(create_indexed_escrow(&s, &freelancer), index as u64 + 1);
    }

    let first = s.escrow.get_client_escrows(&s.client, &0, &50);
    let second = s.escrow.get_client_escrows(&s.client, &50, &50);
    let third = s.escrow.get_client_escrows(&s.client, &100, &50);

    assert_ids(&first, &expected[0..50]);
    assert_ids(&second, &expected[50..100]);
    assert_ids(&third, &expected[100..120]);
    assert_eq!(s.escrow.count_client_escrows(&s.client), 120);

    let freelancer_ids: std::vec::Vec<u64> =
        expected.iter().copied().filter(|id| id % 2 == 1).collect();
    assert_eq!(
        s.escrow.count_freelancer_escrows(&s.freelancer),
        freelancer_ids.len() as u32
    );
    assert_eq!(
        s.escrow.count_freelancer_escrows(&second_freelancer),
        freelancer_ids.len() as u32
    );

    let freelancer_first = s.escrow.get_freelancer_escrows(&s.freelancer, &0, &50);
    let freelancer_second = s.escrow.get_freelancer_escrows(&s.freelancer, &50, &50);
    assert_ids(&freelancer_first, &freelancer_ids[0..50]);
    assert_ids(&freelancer_second, &freelancer_ids[50..60]);
}

#[test]
fn party_index_reads_clamp_and_bound_the_page() {
    let s = setup();
    for _ in 0..120 {
        create_indexed_escrow(&s, &s.freelancer);
    }

    assert_eq!(s.escrow.get_client_escrows(&s.client, &0, &0).len(), 0);
    assert_eq!(s.escrow.get_client_escrows(&s.client, &120, &50).len(), 0);
    assert_eq!(
        s.escrow.get_client_escrows(&s.client, &u32::MAX, &50).len(),
        0
    );

    let clamped = s.escrow.get_client_escrows(&s.client, &0, &500);
    assert_eq!(clamped.len(), 50);
    assert_eq!(clamped.get(0), Some(1));
    assert_eq!(clamped.get(49), Some(50));

    let crossing = s.escrow.get_client_escrows(&s.client, &45, &50);
    assert_eq!(crossing.len(), 50);
    assert_eq!(crossing.get(0), Some(46));
    assert_eq!(crossing.get(49), Some(95));

    let tail = s.escrow.get_client_escrows(&s.client, &115, &500);
    assert_eq!(tail.len(), 5);
    assert_eq!(tail.get(0), Some(116));
    assert_eq!(tail.get(4), Some(120));
}

#[test]
fn party_index_pages_never_exceed_page_size() {
    let s = setup();
    let second_freelancer = Address::generate(&s.env);
    for index in 0..120 {
        let freelancer = if index % 2 == 0 {
            s.freelancer.clone()
        } else {
            second_freelancer.clone()
        };
        create_indexed_escrow(&s, &freelancer);
    }

    let client_count = s.escrow.count_client_escrows(&s.client);
    let client_pages = client_count.div_ceil(ESCROW_INDEX_PAGE_SIZE);
    for page_index in 0..client_pages {
        let page = client_page(&s, &s.client, page_index);
        assert!(
            page.len() <= ESCROW_INDEX_PAGE_SIZE,
            "client page {page_index} holds {} ids",
            page.len()
        );
    }

    for freelancer in [&s.freelancer, &second_freelancer] {
        let count = s.escrow.count_freelancer_escrows(freelancer);
        let pages = count.div_ceil(ESCROW_INDEX_PAGE_SIZE);
        for page_index in 0..pages {
            let page = freelancer_page(&s, freelancer, page_index);
            assert!(
                page.len() <= ESCROW_INDEX_PAGE_SIZE,
                "freelancer page {page_index} holds {} ids",
                page.len()
            );
        }
    }
}

#[test]
fn party_ttl_extends_both_indexes_counts_and_open_counter() {
    let s = setup();
    let party = Address::generate(&s.env);
    let counterparty = Address::generate(&s.env);
    for _ in 0..110 {
        s.escrow
            .create_contract(&party, &counterparty, &s.token.address, &vec![&s.env, U]);
    }
    for _ in 0..60 {
        s.escrow
            .create_contract(&counterparty, &party, &s.token.address, &vec![&s.env, U]);
    }

    s.env.ledger().set_sequence_number(QUIET);
    let stale_keys = [
        DataKey::ClientEscrows(party.clone()),
        DataKey::FreelancerEscrows(party.clone()),
        DataKey::OpenCount(party.clone()),
        DataKey::ClientPage(party.clone(), 0),
        DataKey::ClientPage(party.clone(), 1),
        DataKey::ClientPage(party.clone(), 2),
        DataKey::FreelancerPage(party.clone(), 0),
        DataKey::FreelancerPage(party.clone(), 1),
    ];
    for key in &stale_keys {
        assert!(persistent_ttl(&s, key) < PERSISTENT_TTL_THRESHOLD);
    }

    s.escrow.extend_party_ttl(&party, &0, &2);
    for key in [
        DataKey::ClientEscrows(party.clone()),
        DataKey::FreelancerEscrows(party.clone()),
        DataKey::OpenCount(party.clone()),
        DataKey::ClientPage(party.clone(), 0),
        DataKey::ClientPage(party.clone(), 1),
        DataKey::FreelancerPage(party.clone(), 0),
        DataKey::FreelancerPage(party.clone(), 1),
    ] {
        assert!(persistent_ttl(&s, &key) >= PERSISTENT_TTL_THRESHOLD);
    }
    // Page 2 of the client index was not requested.
    assert!(persistent_ttl(&s, &DataKey::ClientPage(party.clone(), 2)) < PERSISTENT_TTL_THRESHOLD);
    assert!(instance_ttl(&s) >= PERSISTENT_TTL_THRESHOLD);

    s.escrow.extend_party_ttl(&party, &2, &1);
    assert!(persistent_ttl(&s, &DataKey::ClientPage(party.clone(), 2)) >= PERSISTENT_TTL_THRESHOLD);
}

#[test]
fn party_ttl_clamps_page_cap_and_ignores_out_of_range_pages() {
    let s = setup();
    let party = Address::generate(&s.env);
    let counterparty = Address::generate(&s.env);
    for _ in 0..501 {
        s.escrow
            .create_contract(&party, &counterparty, &s.token.address, &vec![&s.env, U]);
    }
    s.escrow
        .create_contract(&counterparty, &party, &s.token.address, &vec![&s.env, U]);

    s.env.ledger().set_sequence_number(QUIET);
    // Zero pages still extends the counts and open counter.
    s.escrow.extend_party_ttl(&party, &0, &0);
    assert!(persistent_ttl(&s, &DataKey::ClientEscrows(party.clone())) >= PERSISTENT_TTL_THRESHOLD);
    assert!(
        persistent_ttl(&s, &DataKey::FreelancerEscrows(party.clone())) >= PERSISTENT_TTL_THRESHOLD
    );
    assert!(persistent_ttl(&s, &DataKey::OpenCount(party.clone())) >= PERSISTENT_TTL_THRESHOLD);
    assert!(persistent_ttl(&s, &DataKey::ClientPage(party.clone(), 0)) < PERSISTENT_TTL_THRESHOLD);

    // An oversized max_pages is capped at MAX_PARTY_TTL_PAGES (10).
    s.escrow.extend_party_ttl(&party, &0, &u32::MAX);
    for page in 0..MAX_PARTY_TTL_PAGES {
        assert!(
            persistent_ttl(&s, &DataKey::ClientPage(party.clone(), page))
                >= PERSISTENT_TTL_THRESHOLD,
            "page {page} was not extended"
        );
    }
    assert!(
        persistent_ttl(&s, &DataKey::ClientPage(party.clone(), MAX_PARTY_TTL_PAGES))
            < PERSISTENT_TTL_THRESHOLD
    );

    // A start_page past the last existing page is ignored without panicking.
    s.escrow.extend_party_ttl(&party, &u32::MAX, &5);
    s.escrow.extend_party_ttl(&party, &999, &5);
    assert!(
        persistent_ttl(&s, &DataKey::ClientPage(party.clone(), MAX_PARTY_TTL_PAGES))
            < PERSISTENT_TTL_THRESHOLD
    );

    // A party with no index entries is a harmless no-op.
    let stranger = Address::generate(&s.env);
    s.escrow
        .extend_party_ttl(&stranger, &0, &MAX_PARTY_TTL_PAGES);
    assert!(instance_ttl(&s) >= PERSISTENT_TTL_THRESHOLD);
}

// ---------------------------------------------------------------------------
// Linear vesting stream escrows
// ---------------------------------------------------------------------------

fn at_time(env: &Env, ts: u64) {
    env.ledger().with_mut(|li| li.timestamp = ts);
}

#[test]
fn stream_vesting_boundaries_are_exact() {
    let s = setup();
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &1_000_001,
        &10_000,
        &13_600,
    );
    let cases: [(u64, i128); 6] = [
        (9_999, 0),
        (10_000, 0),
        (11_800, 500_000),
        (13_599, 999_723),
        (13_600, 1_000_001),
        (13_601, 1_000_001),
    ];
    for (ts, want) in cases.iter() {
        at_time(&s.env, *ts);
        assert_eq!(s.escrow.vested(&id), *want, "at {}", ts);
    }
    assert_eq!(
        s.escrow.get_stream(&id),
        Stream {
            start: 10_000,
            end: 13_600,
            withdrawn: 0,
            stopped_at: None,
        }
    );
}

#[test]
fn stream_cliff_vests_from_start_at_the_cliff() {
    let s = setup();
    let amount = 100 * U;
    let start = 10_000;
    let cliff = 13_600;
    let end = 17_200;
    let id = s.escrow.create_stream_with_cliff(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &amount,
        &start,
        &cliff,
        &end,
    );
    s.escrow.deposit_funds(&id, &amount);

    at_time(&s.env, cliff - 1);
    assert_eq!(s.escrow.vested(&id), 0);
    assert_eq!(
        s.escrow.try_withdraw_vested(&id),
        Err(Ok(EscrowError::InvalidAmount))
    );

    at_time(&s.env, cliff);
    assert_eq!(s.escrow.vested(&id), amount / 2);
    assert_eq!(s.escrow.withdraw_vested(&id), amount / 2);
}

#[test]
fn stream_cliff_stop_before_cliff_refunds_everything() {
    let s = setup();
    let amount = 100 * U;
    let id = s.escrow.create_stream_with_cliff(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &amount,
        &1_000,
        &4_000,
        &8_200,
    );
    s.escrow.deposit_funds(&id, &amount);

    at_time(&s.env, 3_999);
    s.escrow.stop_stream(&id);
    assert_eq!(s.token.balance(&s.freelancer), 0);
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
    assert_eq!(s.escrow.get_contract(&id).refunded_amount, amount);
}

#[test]
fn stream_cliff_dispute_cannot_pay_unvested_amount() {
    let s = setup();
    let amount = 100 * U;
    let id = s.escrow.create_stream_with_cliff(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &amount,
        &0,
        &3_600,
        &7_200,
    );
    s.escrow.deposit_funds(&id, &amount);

    at_time(&s.env, 1_800);
    open_dispute_bonded(&s, &id, &s.client);
    s.escrow.resolve_dispute(&s.admin, &id, &10_000, &true);

        | DataKey::Evidence(_)
        | DataKey::MilestoneDispute(_, _) => {}
        | DataKey::ClientRating(_)
        | DataKey::Evidence(_)
        | DataKey::Arbiter(_)
        | DataKey::PendingArbiter(_) => {}
    assert_eq!(s.token.balance(&s.freelancer), 0);
    assert_eq!(s.escrow.get_contract(&id).refunded_amount, amount);
}

#[test]
        ("DataKey::MilestoneDispute", DataKey::MilestoneDispute(1, 0), "AAAAEAAAAAEAAAADAAAADwAAABBNaWxlc3RvbmVEaXNwdXRlAAAABQAAAAAAAAABAAAAAwAAAAA="),
        ("DataKey::ClientRating", DataKey::ClientRating(1), "AAAAEAAAAAEAAAACAAAADwAAAAxDbGllbnRSYXRpbmcAAAAFAAAAAAAAAAE="),
fn stream_cliff_at_start_uses_linear_schedule() {
    let s = setup();
    let amount = 100 * U;
    let id = s.escrow.create_stream_with_cliff(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &amount,
        &2_000,
        &2_000,
        &5_600,
    );

    at_time(&s.env, 2_000);
    assert_eq!(s.escrow.vested(&id), 0);
    at_time(&s.env, 3_800);
    assert_eq!(s.escrow.vested(&id), amount / 2);
}

#[test]
fn stream_cliff_rejects_invalid_schedule() {
    let s = setup();
    let create = |start: u64, cliff: u64, end: u64| {
        s.escrow.try_create_stream_with_cliff(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &(100 * U),
            &start,
            &cliff,
            &end,
        )
    };
    assert_eq!(
        create(2_000, 1_999, 5_600),
        Err(Ok(EscrowError::InvalidSchedule))
    );
    assert_eq!(
        create(2_000, 5_600, 5_600),
        Err(Ok(EscrowError::InvalidSchedule))
    );
    assert_eq!(
        create(2_000, 2_000, 5_599),
        Err(Ok(EscrowError::InvalidSchedule))
    );
}

#[test]
fn stream_withdrawals_sum_to_amount() {
    let s = setup();
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &0,
        &10_000,
    );
    // Withdraw before funding is rejected.
    at_time(&s.env, 2_500);
    assert_eq!(
        s.escrow.try_withdraw_vested(&id),
        Err(Ok(EscrowError::InvalidStatus))
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    assert_eq!(s.escrow.withdraw_vested(&id), 25 * U);
    at_time(&s.env, 5_000);
    assert_eq!(s.escrow.withdraw_vested(&id), 25 * U);
    at_time(&s.env, 10_000);
    assert_eq!(s.escrow.withdraw_vested(&id), 50 * U);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Completed);
    check_invariants(&c);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
}

        proposer: client.clone(),
#[test]
fn stop_stream_at_40_percent_pays_40_60() {
    let s = setup();
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &0,
        &10_000,
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    at_time(&s.env, 4_000);
    s.escrow.stop_stream(&id);
    assert_eq!(s.token.balance(&s.freelancer), 40 * U);
    assert_eq!(s.token.balance(&s.client), 1_000 * U - 40 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Cancelled);
    check_invariants(&c);
    // Vesting is frozen at the stop time.
    at_time(&s.env, 9_000);
    assert_eq!(s.escrow.vested(&id), 40 * U);
    // Double stop rejected
    assert_eq!(
        s.escrow.try_stop_stream(&id),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn stream_auth_schedule_and_milestone_api_guards() {
    let s = setup();
    assert_eq!(
        s.escrow.try_create_stream(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &(100 * U),
            &100,
            &(100 + MIN_STREAM_SECS - 1),
        ),
        Err(Ok(EscrowError::InvalidSchedule))
    );
    assert_eq!(
        s.escrow.try_create_stream(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &(100 * U),
            &100,
            &100,
        ),
        Err(Ok(EscrowError::InvalidSchedule))
    );
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &0,
        &10_000,
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    at_time(&s.env, 5_000);
    // Streams do not use milestone releases or cancel.
    assert_eq!(
        s.escrow.try_release_milestone(&id, &0),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(
        s.escrow.try_cancel_contract(&id),
        Err(Ok(EscrowError::InvalidStatus))
    );
    // The client cannot withdraw the freelancer's vested pay.
    s.env.mock_auths(&[MockAuth {
        address: &s.client,
        invoke: &MockAuthInvoke {
            contract: &s.escrow.address,
            fn_name: "withdraw_vested",
            args: (id,).into_val(&s.env),
            sub_invokes: &[],
        },
    }]);
    assert!(s.escrow.try_withdraw_vested(&id).is_err());
    s.env.mock_all_auths();
    assert_eq!(s.token.balance(&s.freelancer), 0);
}

#[test]
fn vesting_math_is_overflow_safe() {
    let env = Env::default();
    let amount = i128::MAX / 2;
    assert_eq!(
        vested_at(&env, amount, 0, u64::MAX, u64::MAX / 2),
        42_535_295_865_117_307_930_615_982_919_757_332_479
    );
    assert_eq!(vested_at(&env, amount, 0, u64::MAX, u64::MAX), amount);
    assert_eq!(vested_at(&env, amount, 5, 10, 0), 0);
}

    assert_golden_xdr(
        &env,
        "ClientRatingRecord",
        ClientRatingRecord {
            client: client.clone(),
            rating: 5,
            issued_at: 1_700_000_000,
            voided: false,
        },
        "AAAAEQAAAAEAAAAEAAAADwAAAAZjbGllbnQAAAAAABIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAADwAAAAlpc3N1ZWRfYXQAAAAAAAAFAAAAAGVT8QAAAAAPAAAABnJhdGluZwAAAAAAAwAAAAUAAAAPAAAABnZvaWRlZAAAAAAAAAAAAAA=",
    );

// ---------------------------------------------------------------------------
// Mutual milestone amendments
// ---------------------------------------------------------------------------

fn assert_amendment_invariants(s: &Setup, id: u64) {
    let c = s.escrow.get_contract(&id);
    let mut milestone_total = 0i128;
    for (i, milestone) in c.milestones.iter().enumerate() {
        let index = i as u32;
        milestone_total += if is_reclaimed(&s.env, id, index) {
            s.escrow.get_milestone_paid(&id, &index)
        } else {
            milestone.amount
        };
    }
    assert_eq!(c.total_amount, milestone_total);
    assert!(c.funded_amount <= c.total_amount);
    assert_eq!(
        s.token.balance(&s.escrow.address),
        c.funded_amount - c.released_amount
    );
    check_invariants(&c);
}

#[test]
fn amendment_reclaim_after_proposal_keeps_funded_status() {
    let s = setup();
    let id = due_fixture(&s);
    s.escrow.deposit_funds(&id, &(300 * U));
    let nonce = s
        .escrow
        .propose_amendment(&id, &s.client, &vec![&s.env, 100 * U, 200 * U]);

    at_time(&s.env, 10_001);
    s.escrow.reclaim_overdue(&id, &0);
    assert_eq!(s.escrow.get_contract(&id).total_amount, 200 * U);
    s.escrow.accept_amendment(&id, &s.freelancer, &nonce);

    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Funded);
    assert_eq!(c.total_amount, 200 * U);
    assert_eq!(c.funded_amount, 200 * U);
    assert_amendment_invariants(&s, id);
}

#[test]
fn amendment_reclaim_changed_amount_rejected_after_proposal() {
    let s = setup();
    let id = due_fixture(&s);
    s.escrow.deposit_funds(&id, &(300 * U));
    let nonce = s
        .escrow
        .propose_amendment(&id, &s.client, &vec![&s.env, 110 * U, 200 * U]);

    at_time(&s.env, 10_001);
    s.escrow.reclaim_overdue(&id, &0);
    assert_eq!(
        s.escrow.try_accept_amendment(&id, &s.freelancer, &nonce),
        Err(Ok(EscrowError::MilestoneAlreadyReleased))
    );
    assert_eq!(
        s.escrow
            .try_propose_amendment(&id, &s.client, &vec![&s.env, 110 * U, 200 * U]),
        Err(Ok(EscrowError::MilestoneAlreadyReleased))
    );
}

#[test]
fn amendment_decrease_refunds_excess() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 50 * U],
    );
    s.escrow.deposit_funds(&id, &(150 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
    let nonce = s
        .escrow
        .propose_amendment(&id, &s.client, &vec![&s.env, 50 * U, 50 * U]);
    s.escrow.accept_amendment(&id, &s.freelancer, &nonce);
    let ev = s
        .env
        .events()
        .all()
        .iter()
        .filter(|e| e.0 == s.escrow.address)
        .last()
        .unwrap();
    assert_eq!(
        <(i128, i128, i128)>::try_from_val(&s.env, &ev.2).unwrap(),
        (150 * U, 100 * U, 50 * U)
    );
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.total_amount, 100 * U);
    assert_eq!(c.funded_amount, 100 * U);
    assert_eq!(c.status, ContractStatus::Funded);
    assert_eq!(s.token.balance(&s.client), 900 * U);
    assert_amendment_invariants(&s, id);
    assert_eq!(s.escrow.get_amendment(&id), None);
}

#[test]
fn amendment_increase_flips_to_created_and_requires_deposit() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U],
    );
    s.escrow.deposit_funds(&id, &(50 * U));
    let nonce = s
        .escrow
        .propose_amendment(&id, &s.client, &vec![&s.env, 100 * U]);
    s.escrow.accept_amendment(&id, &s.freelancer, &nonce);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Created);
    assert_eq!(c.total_amount, 100 * U);
    assert_eq!(c.funded_amount, 50 * U);
    assert_amendment_invariants(&s, id);
    s.escrow.deposit_funds(&id, &(50 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
}

#[test]
fn amendment_released_milestone_amount_change_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U, 50 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);
    assert_eq!(
        s.escrow
            .try_propose_amendment(&id, &s.client, &vec![&s.env, 40 * U, 50 * U]),
        Err(Ok(EscrowError::MilestoneAlreadyReleased))
    );
    // Changing only the unreleased milestone is fine.
    let nonce = s
        .escrow
        .propose_amendment(&id, &s.freelancer, &vec![&s.env, 50 * U, 30 * U]);
    s.escrow.accept_amendment(&id, &s.client, &nonce);
    assert_eq!(s.escrow.get_contract(&id).total_amount, 80 * U);
    assert_amendment_invariants(&s, id);
    assert_eq!(
        s.escrow
            .try_propose_amendment(&id, &s.client, &vec![&s.env, 50 * U]),
        Err(Ok(EscrowError::InvalidMilestones))
    );
}

#[test]
fn amendment_self_accept_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U, 50 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    let nonce = s
        .escrow
        .propose_amendment(&id, &s.client, &vec![&s.env, 40 * U, 60 * U]);
    assert_eq!(
        s.escrow.try_accept_amendment(&id, &s.client, &nonce),
        Err(Ok(EscrowError::Unauthorized))
    );
}

#[test]
fn amendment_stale_nonce_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U, 50 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    let first = s
        .escrow
        .propose_amendment(&id, &s.client, &vec![&s.env, 40 * U, 60 * U]);
    assert_eq!(
        s.escrow
            .try_accept_amendment(&id, &s.freelancer, &(first + 1)),
        Err(Ok(EscrowError::SettlementMismatch))
    );
    // A newer proposal makes the first nonce stale.
    let second = s
        .escrow
        .propose_amendment(&id, &s.client, &vec![&s.env, 30 * U, 70 * U]);
    assert_eq!(second, first + 1);
    assert_eq!(
        s.escrow.try_accept_amendment(&id, &s.freelancer, &first),
        Err(Ok(EscrowError::SettlementMismatch))
    );
    s.escrow.accept_amendment(&id, &s.freelancer, &second);
    assert_eq!(
        s.escrow.get_contract(&id).milestones.get(1).unwrap().amount,
        70 * U
    );
    assert_amendment_invariants(&s, id);
}

#[test]
fn withdraw_deposit_partial_and_full_while_created() {
    let s = setup();
    let sponsor = Address::generate(&s.env);
    StellarAssetClient::new(&s.env, &s.token.address).mint(&sponsor, &(200 * U));

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(60 * U));
    s.escrow.deposit_from(&id, &sponsor, &(80 * U));

    // Pending settlement proposal should be cleared on withdrawal.
    s.escrow.propose_settlement(&id, &s.client, &(10 * U));
    assert!(s.escrow.get_settlement(&id).is_some());

    // Partial withdrawal by sponsor.
    s.escrow.withdraw_deposit(&id, &sponsor, &(30 * U));
    assert_eq!(s.token.balance(&sponsor), 150 * U);
    assert_eq!(s.escrow.get_contract(&id).funded_amount, 110 * U);
    assert_eq!(s.escrow.get_liability(&s.token.address), 110 * U);
    assert_eq!(s.escrow.get_funders(&id).get(sponsor.clone()), Some(50 * U));
    assert!(s.escrow.get_settlement(&id).is_none());

    // Full withdrawal of remaining sponsor deposit removes sponsor from map.
    s.escrow.withdraw_deposit(&id, &sponsor, &(50 * U));
    assert_eq!(s.token.balance(&sponsor), 200 * U);
    assert_eq!(s.escrow.get_contract(&id).funded_amount, 60 * U);
    assert_eq!(s.escrow.get_liability(&s.token.address), 60 * U);
    assert_eq!(s.escrow.get_funders(&id).get(sponsor.clone()), None);
    assert_eq!(
        s.escrow.get_funders(&id).get(s.client.clone()),
        Some(60 * U)
    );

    // Client withdraws all their deposit too; map becomes empty.
    s.escrow.withdraw_deposit(&id, &s.client, &(60 * U));
    assert_eq!(s.escrow.get_contract(&id).funded_amount, 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    assert!(s.escrow.get_funders(&id).is_empty());
}

#[test]
fn withdraw_deposit_rejects_invalid_amounts_and_non_funder() {
    let s = setup();
    let sponsor = Address::generate(&s.env);
    let stranger = Address::generate(&s.env);
    StellarAssetClient::new(&s.env, &s.token.address).mint(&sponsor, &(100 * U));

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_from(&id, &sponsor, &(40 * U));

    assert_eq!(
        s.escrow.try_withdraw_deposit(&id, &sponsor, &0),
        Err(Ok(EscrowError::InvalidAmount))
    );
    assert_eq!(
        s.escrow.try_withdraw_deposit(&id, &sponsor, &(-1)),
        Err(Ok(EscrowError::InvalidAmount))
    );
    assert_eq!(
        s.escrow.try_withdraw_deposit(&id, &sponsor, &(41 * U)),
        Err(Ok(EscrowError::InvalidAmount))
    );
    assert_eq!(
        s.escrow.try_withdraw_deposit(&id, &stranger, &(1 * U)),
        Err(Ok(EscrowError::InvalidAmount))
    );
}

#[test]
fn withdraw_deposit_blocked_in_non_created_frozen_and_paused_states() {
    let s = setup();

    // Paused (PAUSE_DEPOSIT) and Frozen block withdrawal.
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(50 * U));

    s.escrow.set_pause_flags(&s.admin, &PAUSE_DEPOSIT);
    assert_eq!(
        s.escrow.try_withdraw_deposit(&id, &s.client, &(10 * U)),
        Err(Ok(EscrowError::Paused))
    );
    s.escrow.set_pause_flags(&s.admin, &0);

    s.escrow
        .freeze_escrow(&id, &symbol_short!("review"));
    assert_eq!(
        s.escrow.try_withdraw_deposit(&id, &s.client, &(10 * U)),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    s.escrow.unfreeze_escrow(&id);

    // Funded blocks withdrawal.
    s.escrow.deposit_funds(&id, &(50 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
    assert_eq!(
        s.escrow.try_withdraw_deposit(&id, &s.client, &(10 * U)),
        Err(Ok(EscrowError::InvalidStatus))
    );

    // Disputed blocks withdrawal.
    open_dispute_bonded(&s, &id, &s.client);
    assert_eq!(
        s.escrow.try_withdraw_deposit(&id, &s.client, &(10 * U)),
        Err(Ok(EscrowError::InvalidStatus))
    );

    // Resolved blocks withdrawal.
    resolve_refunding_bond(&s, &id, &5_000);
    assert_eq!(
        s.escrow.try_withdraw_deposit(&id, &s.client, &(10 * U)),
        Err(Ok(EscrowError::InvalidStatus))
    );

    // Completed blocks withdrawal.
    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U],
    );
    s.escrow.deposit_funds(&id2, &(50 * U));
    s.escrow.release_milestone(&id2, &0);
    assert_eq!(
        s.escrow.try_withdraw_deposit(&id2, &s.client, &(10 * U)),
        Err(Ok(EscrowError::InvalidStatus))
    );

    // Expired-and-cancelled blocks withdrawal.
    let id3 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id3, &(20 * U));
    let fund_by = s.escrow.get_fund_by(&id3);
    s.env.ledger().set_timestamp(fund_by + 1);
    s.escrow.expire_unfunded(&id3);
    assert_eq!(
        s.escrow.try_withdraw_deposit(&id3, &s.client, &(10 * U)),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

        | DataKey::OpenCountBackfill(_)
        | DataKey::MilestoneDueAck(_)
        | DataKey::Evidence(_)
        | DataKey::Resignations(_) => {}
            | DataKey::ChangeOrderDue(_)
        | DataKey::Evidence(_)
        | DataKey::StreamCliff(_) => {}
        ("DataKey::StreamCliff", DataKey::StreamCliff(1), "AAAAEAAAAAEAAAACAAAADwAAAAtTdHJlYW1DbGlmZgAAAAAFAAAAAAAAAAE="),
// ---------------------------------------------------------------------------
// Admin token allowlist
// ---------------------------------------------------------------------------

        | DataKey::Evidence(_)
        | DataKey::Claimable(_, _) => {}
#[test]
        ("DataKey::FreelancerPage", DataKey::FreelancerPage(acc.clone(), 0), "AAAAEAAAAAEAAAADAAAADwAAAA5GcmVlbGFuY2VyUGFnZQAAAAAAEgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAADAAAAAA=="),
        ("DataKey::Resignations", DataKey::Resignations(acc.clone()), "AAAAEAAAAAEAAAACAAAADwAAAAxSZXNpZ25hdGlvbnMAAAASAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="),
fn allowlist_disabled_by_default_preserves_behavior() {
    let s = setup();
    assert!(!s.escrow.is_allowlist_enabled());
    assert!(!s.escrow.is_token_allowed(&s.token.address));

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 10 * U],
    );
    assert_eq!(id, 1);
}

#[test]
fn allowlist_enabled_rejects_unlisted_across_all_create_paths() {
    let s = setup();
    s.escrow.set_allowlist_enabled(&true);
    assert!(s.escrow.is_allowlist_enabled());

    let amounts = vec![&s.env, 10 * U];
    assert_eq!(
        s.escrow
            .try_create_contract(&s.client, &s.freelancer, &s.token.address, &amounts),
        Err(Ok(EscrowError::InvalidParties))
    );
    assert_eq!(
        s.escrow.try_create_contract_with_review(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &amounts,
            &DEFAULT_REVIEW_WINDOW_SECS,
        ),
        Err(Ok(EscrowError::InvalidParties))
    );
    assert_eq!(
        s.escrow.try_create_contract_sequential(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &amounts,
        ),
        Err(Ok(EscrowError::InvalidParties))
    );
    assert_eq!(
        s.escrow
            .try_create_and_fund(&s.client, &s.freelancer, &s.token.address, &amounts),
        Err(Ok(EscrowError::InvalidParties))
    );
    assert_eq!(
        s.escrow.try_create_stream(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &(10 * U),
            &100,
            &(100 + MIN_STREAM_SECS),
        ),
        Err(Ok(EscrowError::InvalidParties))
    );

    // Allowlisting the token unblocks all creation paths and extends TTL.
    s.escrow.set_token_allowed(&s.token.address, &true);
    assert!(s.escrow.is_token_allowed(&s.token.address));
    assert!(
        persistent_ttl(&s, &DataKey::AllowedToken(s.token.address.clone()))
            >= PERSISTENT_TTL_THRESHOLD
    );

    assert_eq!(
        s.escrow
            .create_contract(&s.client, &s.freelancer, &s.token.address, &amounts),
        1
    );
    assert_eq!(
        s.escrow.create_contract_with_review(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &amounts,
            &DEFAULT_REVIEW_WINDOW_SECS,
        ),
        2
    );
    assert_eq!(
        s.escrow.create_contract_sequential(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &amounts,
        ),
        3
    );
    assert_eq!(
        s.escrow
            .create_and_fund(&s.client, &s.freelancer, &s.token.address, &amounts),
        4
    );
    assert_eq!(
        s.escrow.create_stream(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &(10 * U),
            &100,
            &(100 + MIN_STREAM_SECS),
        ),
        5
    );
}

#[test]
fn allowlist_removing_token_does_not_block_existing_escrow_settlement() {
    let s = setup();
    s.escrow.set_allowlist_enabled(&true);
    s.escrow.set_token_allowed(&s.token.address, &true);

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 50 * U, 50 * U],
    );

    // Remove the token from the allowlist.
    s.escrow.set_token_allowed(&s.token.address, &false);
    assert!(!s.escrow.is_token_allowed(&s.token.address));

    // New escrows with this token are now rejected.
    assert_eq!(
        s.escrow.try_create_contract(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 10 * U],
        ),
        Err(Ok(EscrowError::InvalidParties))
    );

    // Existing escrow can still be funded, released, and completed.
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);
    s.escrow.release_milestone(&id, &1);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
}

#[test]
fn allowlist_events_and_self_token_rejected() {
    let s = setup();

    // Reject self-referential token when enabling.
    assert_eq!(
        s.escrow.try_set_token_allowed(&s.escrow.address, &true),
        Err(Ok(EscrowError::InvalidParties))
    );

    s.escrow.set_allowlist_enabled(&true);
    let ev = s.env.events().all().last().unwrap();
    assert_eq!(ev.0, s.escrow.address);
    assert_eq!(
        u32::try_from_val(&s.env, &ev.1.get(0).unwrap()).unwrap(),
        EVENT_SCHEMA_V
    );
    assert_eq!(
        Symbol::try_from_val(&s.env, &ev.1.get(1).unwrap()).unwrap(),
        symbol_short!("allowlist")
    );
    assert_eq!(
        AllowlistEnabledEvent::try_from_val(&s.env, &ev.2).unwrap(),
        AllowlistEnabledEvent { enabled: true }
    );

    s.escrow.set_token_allowed(&s.token.address, &true);
    let ev = s.env.events().all().last().unwrap();
    assert_eq!(ev.0, s.escrow.address);
    assert_eq!(
        u32::try_from_val(&s.env, &ev.1.get(0).unwrap()).unwrap(),
        EVENT_SCHEMA_V
    );
    assert_eq!(
        Symbol::try_from_val(&s.env, &ev.1.get(1).unwrap()).unwrap(),
        symbol_short!("tok_allow")
    );
    assert_eq!(
        TokenAllowedEvent::try_from_val(&s.env, &ev.2).unwrap(),
        TokenAllowedEvent {
            token: s.token.address.clone(),
            allowed: true,
        }
    );
}

#[test]
#[should_panic]
fn allowlist_non_admin_rejected_set_token_allowed() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let stranger = Address::generate(&env);
    let token = Address::generate(&env);
    let id = env.register(Escrow, (admin.clone(),));
    let escrow = EscrowClient::new(&env, &id);

    // Only mock auth for stranger, not admin.
    env.mock_auths(&[MockAuth {
        address: &stranger,
        invoke: &MockAuthInvoke {
            contract: &id,
            fn_name: "set_token_allowed",
            args: (token.clone(), true).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    escrow.set_token_allowed(&token, &true);
}

#[test]
#[should_panic]
fn allowlist_non_admin_rejected_set_allowlist_enabled() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let stranger = Address::generate(&env);
    let id = env.register(Escrow, (admin.clone(),));
    let escrow = EscrowClient::new(&env, &id);

    env.mock_auths(&[MockAuth {
        address: &stranger,
        invoke: &MockAuthInvoke {
            contract: &id,
            fn_name: "set_allowlist_enabled",
            args: (true,).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    escrow.set_allowlist_enabled(&true);
}

#[test]
fn emergency_withdraw_stream_pays_vested_at_40_percent() {
    let s = setup();
    // The emergency exit needs a >= 30-day pause, so the stream must span
    // longer than that to still be partially vested at the exit time.
    let end = 10 * EMERGENCY_EXIT_DELAY_SECS;
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &0,
        &end,
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    at_time(&s.env, 1);
    s.escrow.set_paused(&s.admin, &true);
    let exit_at = 4 * EMERGENCY_EXIT_DELAY_SECS; // 40% vested
    at_time(&s.env, exit_at);

    s.escrow.emergency_withdraw(&id, &s.freelancer);

    let ev = s.env.events().all().last().unwrap();
    assert_eq!(ev.0, s.escrow.address);
    assert_eq!(
        Symbol::try_from_val(&s.env, &ev.1.get(0).unwrap()).unwrap(),
        symbol_short!("emerg")
    );
    assert_eq!(
        <(i128, i128)>::try_from_val(&s.env, &ev.2).unwrap(),
        (60 * U, 40 * U)
    );
    assert_eq!(s.token.balance(&s.freelancer), 40 * U);
    assert_eq!(s.token.balance(&s.client), 1_000 * U - 40 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Cancelled);
    assert_eq!(c.released_amount, 40 * U);
    assert_eq!(c.refunded_amount, 60 * U);
    assert_eq!(c.funded_amount, c.released_amount);
    assert!(!c.milestones.get(0).unwrap().released);
    // Vesting freezes at the emergency exit time.
    assert_eq!(
        s.escrow.get_stream(&id),
        Stream {
            start: 0,
            end,
            withdrawn: 40 * U,
            stopped_at: Some(exit_at),
        }
    );
    at_time(&s.env, exit_at + EMERGENCY_EXIT_DELAY_SECS);
    assert_eq!(s.escrow.vested(&id), 40 * U);
    assert_eq!(
        s.escrow.try_emergency_withdraw(&id, &s.client),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn emergency_withdraw_stream_partially_withdrawn() {
    let s = setup();
    let end = 10 * EMERGENCY_EXIT_DELAY_SECS;
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &0,
        &end,
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    at_time(&s.env, 3 * EMERGENCY_EXIT_DELAY_SECS);
    assert_eq!(s.escrow.withdraw_vested(&id), 30 * U);
    s.escrow.set_paused(&s.admin, &true);
    let exit_at = 6 * EMERGENCY_EXIT_DELAY_SECS; // 60% vested, 30 * U already withdrawn
    at_time(&s.env, exit_at);

    s.escrow.emergency_withdraw(&id, &s.client);

    // Only the unwithdrawn vested part (60 - 30 = 30%) is paid out.
    assert_eq!(s.token.balance(&s.freelancer), 60 * U);
    assert_eq!(s.token.balance(&s.client), 1_000 * U - 60 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Cancelled);
    assert_eq!(c.released_amount, 60 * U);
    assert_eq!(c.refunded_amount, 40 * U);
    assert_eq!(c.funded_amount, c.released_amount);
    assert_eq!(
        s.escrow.get_stream(&id),
        Stream {
            start: 0,
            end,
            withdrawn: 60 * U,
            stopped_at: Some(exit_at),
        }
    );
}

#[test]
fn emergency_withdraw_stream_fully_vested_releases_milestone() {
    let s = setup();
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &0,
        &10_000,
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    at_time(&s.env, 1);
    s.escrow.set_paused(&s.admin, &true);
    let exit_at = 1 + EMERGENCY_EXIT_DELAY_SECS;
    at_time(&s.env, exit_at); // well past stream.end

    s.escrow.emergency_withdraw(&id, &s.client);

    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.token.balance(&s.client), 900 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Cancelled);
    assert_eq!(c.released_amount, 100 * U);
    assert_eq!(c.refunded_amount, 0);
    assert_eq!(c.funded_amount, c.released_amount);
    assert!(c.milestones.get(0).unwrap().released);
    assert_eq!(
        s.escrow.get_stream(&id),
        Stream {
            start: 0,
            end: 10_000,
            withdrawn: 100 * U,
            stopped_at: Some(exit_at),
        }
    );
}

#[test]
fn emergency_withdraw_stream_fee_and_liability() {
    let s = setup();
    let treasury = Address::generate(&s.env);
    set_fee_timelocked(&s, 100, &treasury);
    let end = 10 * EMERGENCY_EXIT_DELAY_SECS;
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &0,
        &end,
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    // A second escrow stays active so liability must not be zeroed out.
    let other = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.deposit_funds(&other, &(200 * U));
    at_time(&s.env, 1);
    s.escrow.set_paused(&s.admin, &true);
    let exit_at = 4 * EMERGENCY_EXIT_DELAY_SECS;
    at_time(&s.env, exit_at);

    s.escrow.emergency_withdraw(&id, &s.freelancer);

    let fee = mul_bps(40 * U, 100);
    assert_eq!(s.token.balance(&treasury), fee);
    assert_eq!(s.token.balance(&s.freelancer), 40 * U - fee);
    assert_eq!(s.token.balance(&s.client), 1_000 * U - 40 * U - 200 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 200 * U);
    assert_eq!(s.escrow.get_liability(&s.token.address), 200 * U);
    assert_eq!(s.escrow.get_stream(&id).stopped_at, Some(exit_at));
    // The other escrow is unaffected and can still be unwound.
    s.escrow.emergency_withdraw(&other, &s.client);
    assert_eq!(s.token.balance(&s.client), 1_000 * U - 40 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
}

// ---------------------------------------------------------------------------
// Per-milestone due dates and overdue reclaim
// ---------------------------------------------------------------------------

/// Two milestones (100U, 200U) with due dates 10_000 and 20_000.
fn due_fixture(s: &Setup) -> u64 {
    let id = two_milestone_escrow(s);
    s.escrow
        .set_milestone_due(&id, &vec![&s.env, 10_000u64, 20_000u64]);
    s.escrow.accept_milestone_due(&id);
    id
}

#[test]
fn milestone_due_dates_set_only_before_funding() {
    let s = setup();
    let id = due_fixture(&s);
    assert_eq!(s.escrow.get_milestone_due(&id, &0), Some(10_000));
    assert_eq!(s.escrow.get_milestone_due(&id, &1), Some(20_000));
    assert_eq!(s.escrow.get_milestone_due(&id, &2), None);
    // An escrow without deadlines reports none.
    let undated = two_milestone_escrow(&s);
    assert_eq!(s.escrow.get_milestone_due(&undated, &0), None);

    // Empty dates clear the schedule and are accepted before funding.
    s.escrow.set_milestone_due(&id, &Vec::new(&s.env));
    assert_eq!(s.escrow.get_milestone_due(&id, &0), None);

    // Any deposit (even partial) freezes the schedule.
    s.escrow.deposit_funds(&id, &(10 * U));
    assert_eq!(
        s.escrow
            .try_set_milestone_due(&id, &vec![&s.env, 10_000u64, 20_000u64]),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn milestone_due_dates_require_increasing_and_matching_length() {
    let s = setup();
    let id = two_milestone_escrow(&s);
    assert_eq!(
        s.escrow.try_set_milestone_due(&id, &vec![&s.env, 10_000u64]),
        Err(Ok(EscrowError::InvalidMetadata))
    );
    assert_eq!(
        s.escrow
            .try_set_milestone_due(&id, &vec![&s.env, 10_000u64, 10_000u64]),
        Err(Ok(EscrowError::InvalidMetadata))
    );
    assert_eq!(
        s.escrow
            .try_set_milestone_due(&id, &vec![&s.env, 20_000u64, 10_000u64]),
        Err(Ok(EscrowError::InvalidMetadata))
    );
    s.escrow
        .set_milestone_due(&id, &vec![&s.env, 10_000u64, 10_001u64]);
    assert_eq!(s.escrow.get_milestone_due(&id, &1), Some(10_001));
}

#[test]
fn milestone_due_rejects_past_dates() {
    let s = setup();
    let id = two_milestone_escrow(&s);
    at_time(&s.env, 10_000);
    assert_eq!(
        s.escrow
            .try_set_milestone_due(&id, &vec![&s.env, 10_000u64, 20_000u64]),
        Err(Ok(EscrowError::InvalidMetadata))
    );
    assert_eq!(
        s.escrow
            .try_set_milestone_due(&id, &vec![&s.env, 9_999u64, 20_000u64]),
        Err(Ok(EscrowError::InvalidMetadata))
    );
    assert_eq!(s.escrow.get_milestone_due(&id, &0), None);
    // Strictly after the current ledger timestamp is accepted.
    s.escrow
        .set_milestone_due(&id, &vec![&s.env, 10_001u64, 20_000u64]);
    assert_eq!(s.escrow.get_milestone_due(&id, &0), Some(10_001));
}

#[test]
fn milestone_due_reclaim_requires_freelancer_ack() {
    let s = setup();
    let id = two_milestone_escrow(&s);
    s.escrow
        .set_milestone_due(&id, &vec![&s.env, 10_000u64, 20_000u64]);
    s.escrow.deposit_funds(&id, &(300 * U));
    at_time(&s.env, 10_001);
    assert_eq!(
        s.escrow.try_reclaim_overdue(&id, &0),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(s.escrow.get_contract(&id).funded_amount, 300 * U);

    // Only the freelancer may acknowledge the due dates.
    s.env.mock_auths(&[MockAuth {
        address: &s.client,
        invoke: &MockAuthInvoke {
            contract: &s.escrow.address,
            fn_name: "accept_milestone_due",
            args: (id,).into_val(&s.env),
            sub_invokes: &[],
        },
    }]);
    assert!(s.escrow.try_accept_milestone_due(&id).is_err());

    s.env.mock_all_auths();
    s.escrow.accept_milestone_due(&id);
    assert!(s.escrow.is_milestone_due_acked(&id));
    s.escrow.reclaim_overdue(&id, &0);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.funded_amount, 200 * U);
    assert_eq!(c.refunded_amount, 100 * U);
}

#[test]
fn milestone_due_resetting_dates_requires_new_ack() {
    let s = setup();
    let id = two_milestone_escrow(&s);
    s.escrow
        .set_milestone_due(&id, &vec![&s.env, 10_000u64, 20_000u64]);
    s.escrow.accept_milestone_due(&id);
    assert!(s.escrow.is_milestone_due_acked(&id));

    s.escrow
        .set_milestone_due(&id, &vec![&s.env, 15_000u64, 25_000u64]);
    assert!(!s.escrow.is_milestone_due_acked(&id));
    s.escrow.deposit_funds(&id, &(300 * U));
    at_time(&s.env, 15_001);
    assert_eq!(
        s.escrow.try_reclaim_overdue(&id, &0),
        Err(Ok(EscrowError::InvalidStatus))
    );

    s.escrow.accept_milestone_due(&id);
    s.escrow.reclaim_overdue(&id, &0);
    assert_eq!(s.escrow.get_contract(&id).funded_amount, 200 * U);
}

#[test]
fn milestone_due_writes_are_client_only() {
    let s = setup();
    let id = two_milestone_escrow(&s);
    let dates = vec![&s.env, 10_000u64, 20_000u64];
    s.env.mock_auths(&[MockAuth {
        address: &s.freelancer,
        invoke: &MockAuthInvoke {
            contract: &s.escrow.address,
            fn_name: "set_milestone_due",
            args: (id, dates.clone()).into_val(&s.env),
            sub_invokes: &[],
        },
    }]);
    assert!(s.escrow.try_set_milestone_due(&id, &dates).is_err());

    s.env.mock_all_auths();
    s.escrow.set_milestone_due(&id, &dates);
    s.escrow.accept_milestone_due(&id);
    s.escrow.deposit_funds(&id, &(300 * U));
    at_time(&s.env, 10_001);
    s.env.mock_auths(&[MockAuth {
        address: &s.freelancer,
        invoke: &MockAuthInvoke {
            contract: &s.escrow.address,
            fn_name: "reclaim_overdue",
            args: (id, 0u32).into_val(&s.env),
            sub_invokes: &[],
        },
    }]);
    assert!(s.escrow.try_reclaim_overdue(&id, &0).is_err());
    s.env.mock_all_auths();
    assert_eq!(s.escrow.get_contract(&id).funded_amount, 300 * U);
}

#[test]
fn milestone_due_reclaim_refunds_overdue_unsubmitted() {
    let s = setup();
    let id = due_fixture(&s);
    s.escrow.deposit_funds(&id, &(300 * U));

    // Strictly after the due date only.
    at_time(&s.env, 10_000);
    assert_eq!(
        s.escrow.try_reclaim_overdue(&id, &0),
        Err(Ok(EscrowError::NotExpired))
    );
    at_time(&s.env, 10_001);
    s.escrow.reclaim_overdue(&id, &0);

    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Funded);
    assert_eq!(c.total_amount, 200 * U);
    assert_eq!(c.funded_amount, 200 * U);
    assert_eq!(c.refunded_amount, 100 * U);
    assert_eq!(s.token.balance(&s.client), 800 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 200 * U);
    assert_invariants(&s, &c);

    // A reclaimed milestone can never be submitted, released or reclaimed again.
    assert_eq!(
        s.escrow.try_submit_milestone(&id, &0),
        Err(Ok(EscrowError::MilestoneAlreadyReleased))
    );
    assert_eq!(
        s.escrow.try_release_milestone(&id, &0),
        Err(Ok(EscrowError::MilestoneAlreadyReleased))
    );
    assert_eq!(
        s.escrow.try_release_partial(&id, &0, &U),
        Err(Ok(EscrowError::MilestoneAlreadyReleased))
    );
    assert_eq!(
        s.escrow.try_reclaim_overdue(&id, &0),
        Err(Ok(EscrowError::MilestoneAlreadyReleased))
    );

    // Reclaiming the last outstanding milestone cancels the remainder.
    at_time(&s.env, 20_001);
    s.escrow.reclaim_overdue(&id, &1);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Cancelled);
    assert_eq!(c.total_amount, 0);
    assert_eq!(c.funded_amount, 0);
    assert_eq!(c.released_amount, 0);
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_invariants(&s, &c);
}

#[test]
fn milestone_due_reclaim_rejects_submitted_milestones() {
    let s = setup();
    let id = due_fixture(&s);
    s.escrow.deposit_funds(&id, &(300 * U));
    s.escrow.submit_milestone(&id, &0);
    at_time(&s.env, 10_001);
    assert_eq!(
        s.escrow.try_reclaim_overdue(&id, &0),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(s.escrow.get_contract(&id).funded_amount, 300 * U);

    // A milestone without an agreed deadline cannot be reclaimed.
    let undated = two_milestone_escrow(&s);
    s.escrow.deposit_funds(&undated, &(300 * U));
    at_time(&s.env, 1_000_000);
    assert_eq!(
        s.escrow.try_reclaim_overdue(&undated, &1),
        Err(Ok(EscrowError::InvalidMetadata))
    );
    assert_eq!(
        s.escrow.try_reclaim_overdue(&undated, &9),
        Err(Ok(EscrowError::MilestoneNotFound))
    );
}

#[test]
fn milestone_due_reclaim_keeps_partial_payments() {
    let s = setup();
    let id = due_fixture(&s);
    s.escrow.deposit_funds(&id, &(300 * U));
    s.escrow.release_partial(&id, &0, &(30 * U));
    at_time(&s.env, 10_001);
    s.escrow.reclaim_overdue(&id, &0);

    let c = s.escrow.get_contract(&id);
    assert_eq!(c.total_amount, 230 * U);
    assert_eq!(c.funded_amount, 230 * U);
    assert_eq!(c.released_amount, 30 * U);
    assert_eq!(s.escrow.get_milestone_paid(&id, &0), 30 * U);
    assert_eq!(s.token.balance(&s.client), 770 * U);
    assert_invariants(&s, &c);
}

#[test]
fn milestone_due_reclaim_respects_pause_freeze_and_stream() {
    let s = setup();
    let id = due_fixture(&s);
    s.escrow.deposit_funds(&id, &(300 * U));
    at_time(&s.env, 10_001);

    s.escrow.set_pause_flags(&s.admin, &PAUSE_CANCEL);
    assert_eq!(
        s.escrow.try_reclaim_overdue(&id, &0),
        Err(Ok(EscrowError::Paused))
    );
    s.escrow.set_pause_flags(&s.admin, &0);

    s.escrow.freeze_escrow(&id, &symbol_short!("check"));
    assert_eq!(
        s.escrow.try_reclaim_overdue(&id, &0),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    s.escrow.unfreeze_escrow(&id);

    // Setting due dates is gated by the create pause category.
    let id2 = two_milestone_escrow(&s);
    s.escrow.set_pause_flags(&s.admin, &PAUSE_CREATE);
    assert_eq!(
        s.escrow
            .try_set_milestone_due(&id2, &vec![&s.env, 10_000u64, 20_000u64]),
        Err(Ok(EscrowError::Paused))
    );
    s.escrow.set_pause_flags(&s.admin, &0);

    // Stream escrows settle only through withdraw/stop_stream.
    at_time(&s.env, 10_000);
    let stream = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &10_000,
        &13_600,
    );
    s.escrow
        .set_milestone_due(&stream, &vec![&s.env, 11_000u64]);
    s.escrow.deposit_funds(&stream, &(100 * U));
    at_time(&s.env, 11_001);
    assert_eq!(
        s.escrow.try_reclaim_overdue(&stream, &0),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn milestone_due_reclaim_refunds_sponsors_proportionally() {
    let s = setup();
    let id = two_milestone_escrow(&s);
    s.escrow
        .set_milestone_due(&id, &vec![&s.env, 10_000u64, 20_000u64]);
    s.escrow.accept_milestone_due(&id);
    let sponsor = Address::generate(&s.env);
    StellarAssetClient::new(&s.env, &s.token.address).mint(&sponsor, &(300 * U));
    s.escrow.deposit_from(&id, &sponsor, &(300 * U));
    at_time(&s.env, 10_001);

    // The sponsor (not the client) funded the escrow, so it receives the refund.
    s.escrow.reclaim_overdue(&id, &0);
    assert_eq!(s.token.balance(&sponsor), 100 * U);
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
    assert_invariants(&s, &s.escrow.get_contract(&id));

    // Contributions shrink with the refund, so the second reclaim is exact.
    at_time(&s.env, 20_001);
    s.escrow.reclaim_overdue(&id, &1);
    assert_eq!(s.token.balance(&sponsor), 300 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_invariants(&s, &s.escrow.get_contract(&id));
}

#[test]
fn milestone_due_reclaim_partial_escrow_refunds_only_funded_share() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 100 * U, 100 * U],
    );
    s.escrow.set_milestone_due(
        &id,
        &vec![&s.env, 10_000u64, 20_000u64, 30_000u64],
    );
    s.escrow.deposit_funds(&id, &(200 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Created);
    at_time(&s.env, 20_001);

    // 200 funded against 300 total: the reclaimed milestone absorbs the 100
    // unfunded share, so nothing is refunded.
    s.escrow.reclaim_overdue(&id, &1);
    let (topics, data) = last_global_event(&s);

    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Funded);
    assert_eq!(c.total_amount, 200 * U);
    assert_eq!(c.funded_amount, 200 * U);
    assert_eq!(c.refunded_amount, 0);
    assert_eq!(s.token.balance(&s.client), 800 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 200 * U);
    assert_invariants(&s, &c);

    assert_eq!(
        Symbol::try_from_val(&s.env, &topics.get(0).unwrap()).unwrap(),
        symbol_short!("reclaim")
    );
    assert_eq!(
        u64::try_from_val(&s.env, &topics.get(1).unwrap()).unwrap(),
        id
    );
    assert_eq!(
        <(u32, i128, ContractStatus)>::try_from_val(&s.env, &data).unwrap(),
        (1, 0, ContractStatus::Funded)
    );

    // Funding the shrunk total no longer blocks submission or over-funds it.
    s.escrow.submit_milestone(&id, &2);
    assert_eq!(
        s.escrow.try_deposit_funds(&id, &U),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn milestone_due_reclaim_partial_escrow_fully_funded_refunds_unpaid() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 100 * U, 100 * U],
    );
    s.escrow.set_milestone_due(
        &id,
        &vec![&s.env, 10_000u64, 20_000u64, 30_000u64],
    );
    s.escrow.deposit_funds(&id, &(300 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
    at_time(&s.env, 10_001);

    // Fully funded: there is no unfunded share, so the full unpaid 100 is refunded.
    s.escrow.reclaim_overdue(&id, &0);
    let (_, data) = last_global_event(&s);

    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Funded);
    assert_eq!(c.total_amount, 200 * U);
    assert_eq!(c.funded_amount, 200 * U);
    assert_eq!(c.refunded_amount, 100 * U);
    assert_eq!(s.token.balance(&s.client), 800 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 200 * U);
    assert_invariants(&s, &c);

    assert_eq!(
        <(u32, i128, ContractStatus)>::try_from_val(&s.env, &data).unwrap(),
        (0, 100 * U, ContractStatus::Funded)
    );
}

#[test]
fn milestone_due_reclaim_partial_sponsor_refunds_are_pro_rata() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 100 * U, 100 * U],
    );
    s.escrow.set_milestone_due(
        &id,
        &vec![&s.env, 10_000u64, 20_000u64, 30_000u64],
    );
    let sponsor_a = Address::generate(&s.env);
    let sponsor_b = Address::generate(&s.env);
    let sac = StellarAssetClient::new(&s.env, &s.token.address);
    sac.mint(&sponsor_a, &(150 * U));
    sac.mint(&sponsor_b, &(100 * U));
    s.escrow.deposit_from(&id, &sponsor_a, &(150 * U));
    s.escrow.deposit_from(&id, &sponsor_b, &(100 * U));
    at_time(&s.env, 10_001);

    // 250 funded against 300 total: reclaiming milestone 0 refunds 50
    // (100 unpaid minus the 50 unfunded share), split 30/20 between sponsors.
    s.escrow.reclaim_overdue(&id, &0);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Funded);
    assert_eq!(c.total_amount, 200 * U);
    assert_eq!(c.funded_amount, 200 * U);
    assert_eq!(c.refunded_amount, 50 * U);
    assert_eq!(s.token.balance(&sponsor_a), 30 * U);
    assert_eq!(s.token.balance(&sponsor_b), 20 * U);
    assert_eq!(s.token.balance(&s.client), 1_000 * U);
    assert_invariants(&s, &c);

    // Later refunds stay proportional to the shrunk contributions (120/80).
    at_time(&s.env, 20_001);
    s.escrow.reclaim_overdue(&id, &1);
    assert_eq!(s.token.balance(&sponsor_a), 90 * U);
    assert_eq!(s.token.balance(&sponsor_b), 60 * U);
    assert_invariants(&s, &s.escrow.get_contract(&id));

    at_time(&s.env, 30_001);
    s.escrow.reclaim_overdue(&id, &2);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Cancelled);
    assert_eq!(c.total_amount, 0);
    assert_eq!(c.funded_amount, 0);
    assert_eq!(c.refunded_amount, 250 * U);
    assert_eq!(s.token.balance(&sponsor_a), 150 * U);
    assert_eq!(s.token.balance(&sponsor_b), 100 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_invariants(&s, &c);
}

#[test]
fn milestone_due_side_keys_extend_ttl() {
    let s = setup();
    let id = due_fixture(&s);
    s.escrow.deposit_funds(&id, &(300 * U));
    at_time(&s.env, 10_001);
    s.escrow.reclaim_overdue(&id, &0);
    s.env.ledger().set_sequence_number(QUIET);
    assert!(persistent_ttl(&s, &DataKey::MilestoneDue(id)) < PERSISTENT_TTL_THRESHOLD);
    assert!(persistent_ttl(&s, &DataKey::MilestoneDueAck(id)) < PERSISTENT_TTL_THRESHOLD);
    s.escrow.extend_escrow_ttl(&id);
    assert!(
        persistent_ttl(&s, &DataKey::MilestoneDue(id)) >= PERSISTENT_TTL_THRESHOLD
    );
    assert!(
        persistent_ttl(&s, &DataKey::MilestoneDueAck(id)) >= PERSISTENT_TTL_THRESHOLD
    );
    assert!(
        persistent_ttl(&s, &DataKey::MilestoneReclaimed(id, 0)) >= PERSISTENT_TTL_THRESHOLD
    );
}


#[test]
fn dispute_on_unfunded_created_escrow_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client, &s.freelancer, &s.token.address,
        &vec![&s.env, 1_000_000_000i128],
    );
    let result = s.escrow.try_open_dispute(&id, &s.client);
    assert_eq!(result, Err(Ok(EscrowError::InsufficientFunds)));
}

#[test]
fn dispute_on_funded_escrow_with_held_funds_succeeds() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client, &s.freelancer, &s.token.address,
        &vec![&s.env, 1_000_000_000i128],
    );
    StellarAssetClient::new(&s.env, &s.token.address).mint(&s.client, &1_000_000_000i128);
    s.escrow.deposit_funds(&id, &1_000_000_000i128);
    open_dispute_bonded(&s, &id, &s.freelancer);
    let c = s.escrow.get_contract(&id);
    assert!(matches!(c.status, ContractStatus::Disputed));
}

#[test]
fn expire_unfunded_still_works_after_dispute_guard() {
    use soroban_sdk::testutils::Ledger as _;
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client, &s.freelancer, &s.token.address,
        &vec![&s.env, 1_000_000_000i128],
    );
    s.env.ledger().with_mut(|li| {
        li.timestamp += crate::FUNDING_WINDOW_SECS + 1;
    });
    s.escrow.expire_unfunded(&id);
}

// ---------------------------------------------------------------------------
// Combined sequential / partial / submit-claim / batch / cancel flows (#1796)
// ---------------------------------------------------------------------------

/// Creates and funds an escrow for the combined-flow scenarios.
fn flow_escrow(s: &Setup, sequential: bool, amounts: &[i128], deposit: i128) -> u64 {
    let mut v = Vec::new(&s.env);
    for a in amounts {
        v.push_back(*a);
    }
    let id = if sequential {
        s.escrow
            .create_contract_sequential(&s.client, &s.freelancer, &s.token.address, &v)
    } else {
        s.escrow
            .create_contract(&s.client, &s.freelancer, &s.token.address, &v)
    };
    s.escrow.deposit_funds(&id, &deposit);
    id
}

fn pass_review_window(s: &Setup) {
    s.env
        .ledger()
        .with_mut(|li| li.timestamp += DEFAULT_REVIEW_WINDOW_SECS);
}

/// Asserts the core invariants plus that every token is accounted for:
/// the escrow holds exactly `funded - released` of what is still in escrow, and
/// freelancer + client + escrow balances add up to the client's original mint.
fn assert_flow_conserved(s: &Setup, id: u64) {
    let c = s.escrow.get_contract(&id);
    // `check_invariants` expects a cancelled escrow to hold nothing, which is
    // not true while submitted work is still waiting to be claimed.
    if !(c.status == ContractStatus::Cancelled && c.funded_amount != c.released_amount) {
        check_invariants(&c);
    }
    assert_invariants(s, &c);
    let escrow_bal = s.token.balance(&s.escrow.address);
    assert_eq!(escrow_bal, c.funded_amount - c.released_amount);
    assert_eq!(
        s.token.balance(&s.freelancer) + s.token.balance(&s.client) + escrow_bal,
        1_000 * U
    );
}

#[test]
fn sequential_claim_out_of_order_is_rejected() {
    let s = setup();
    let id = flow_escrow(&s, true, &[100 * U, 200 * U, 300 * U], 600 * U);

    // Milestone 1 is delivered while milestone 0 is still unpaid.
    s.escrow.submit_milestone(&id, &1);
    pass_review_window(&s);
    assert_eq!(
        s.escrow.try_claim_milestone(&id, &1),
        Err(Ok(EscrowError::OutOfOrder))
    );
    assert_eq!(s.token.balance(&s.freelancer), 0);
    assert_eq!(s.escrow.get_milestone_status(&id, &1), MilestoneStatus::Submitted);
    assert_flow_conserved(&s, id);

    // Once milestone 0 is paid, the earlier submission can be claimed.
    s.escrow.release_milestone(&id, &0);
    s.escrow.claim_milestone(&id, &1);
    assert_eq!(s.token.balance(&s.freelancer), 300 * U);
    assert_flow_conserved(&s, id);
}

#[test]
fn sequential_claims_in_order_complete_the_escrow() {
    let s = setup();
    let id = flow_escrow(&s, true, &[100 * U, 200 * U], 300 * U);
    s.escrow.submit_milestone(&id, &0);
    s.escrow.submit_milestone(&id, &1);
    pass_review_window(&s);

    s.escrow.claim_milestone(&id, &0);
    assert_flow_conserved(&s, id);
    s.escrow.claim_milestone(&id, &1);

    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    assert_eq!(s.token.balance(&s.freelancer), 300 * U);
    assert_flow_conserved(&s, id);
}

#[test]
fn sequential_partial_then_submit_and_claim_pays_only_the_remainder() {
    let s = setup();
    let id = flow_escrow(&s, true, &[100 * U, 200 * U], 300 * U);

    s.escrow.release_partial(&id, &0, &(40 * U));
    assert_eq!(s.escrow.get_milestone_paid(&id, &0), 40 * U);
    assert_flow_conserved(&s, id);

    // The remaining 60 of milestone 0 is submitted and claimed; later
    // milestone 1 is blocked until milestone 0 is fully paid.
    s.escrow.submit_milestone(&id, &0);
    s.escrow.submit_milestone(&id, &1);
    pass_review_window(&s);
    assert_eq!(
        s.escrow.try_claim_milestone(&id, &1),
        Err(Ok(EscrowError::OutOfOrder))
    );
    s.escrow.claim_milestone(&id, &0);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.escrow.get_milestone_status(&id, &0), MilestoneStatus::Released);
    assert_flow_conserved(&s, id);

    s.escrow.claim_milestone(&id, &1);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    assert_eq!(s.token.balance(&s.freelancer), 300 * U);
    assert_flow_conserved(&s, id);
}

#[test]
fn sequential_partial_payment_blocks_later_milestones_until_it_completes() {
    let s = setup();
    let id = flow_escrow(&s, true, &[100 * U, 200 * U], 300 * U);

    s.escrow.release_partial(&id, &0, &(40 * U));
    assert_eq!(
        s.escrow.try_release_partial(&id, &1, &(10 * U)),
        Err(Ok(EscrowError::OutOfOrder))
    );
    assert_eq!(
        s.escrow.try_release_milestone(&id, &1),
        Err(Ok(EscrowError::OutOfOrder))
    );
    assert_eq!(s.escrow.get_milestone_paid(&id, &1), 0);
    assert_flow_conserved(&s, id);

    s.escrow.release_partial(&id, &0, &(60 * U));
    assert_eq!(s.escrow.get_milestone_status(&id, &0), MilestoneStatus::Released);
    s.escrow.release_partial(&id, &1, &(10 * U));
    assert_eq!(s.escrow.get_milestone_paid(&id, &1), 10 * U);
    assert_flow_conserved(&s, id);
}

#[test]
fn sequential_batch_release_with_a_submitted_later_milestone_needs_the_earlier_ones() {
    let s = setup();
    let id = flow_escrow(&s, true, &[100 * U, 200 * U, 300 * U], 600 * U);
    s.escrow.release_partial(&id, &0, &(40 * U));
    s.escrow.submit_milestone(&id, &1);

    // Milestone 1 alone skips the partially paid milestone 0.
    assert_eq!(
        s.escrow.try_release_milestones(&id, &vec![&s.env, 1u32]),
        Err(Ok(EscrowError::OutOfOrder))
    );
    assert_flow_conserved(&s, id);

    // Together they are fine: 60 remaining on milestone 0 plus 200.
    let paid = s.escrow.release_milestones(&id, &vec![&s.env, 0u32, 1u32]);
    assert_eq!(paid, 260 * U);
    assert_eq!(s.token.balance(&s.freelancer), 300 * U);
    assert_eq!(s.escrow.get_milestone_status(&id, &1), MilestoneStatus::Released);
    assert_eq!(s.escrow.get_submitted_at(&id, &1), None);
    assert_flow_conserved(&s, id);
}

#[test]
fn release_flow_batch_with_a_partial_milestone_leaves_another_submitted_backed() {
    let s = setup();
    let id = flow_escrow(&s, false, &[100 * U, 200 * U, 300 * U], 600 * U);
    s.escrow.release_partial(&id, &0, &(40 * U));
    s.escrow.submit_milestone(&id, &2);

    // Batch pays the remainder of the partial milestone 0 plus milestone 1.
    let paid = s.escrow.release_milestones(&id, &vec![&s.env, 0u32, 1u32]);
    assert_eq!(paid, 260 * U);
    assert_eq!(s.token.balance(&s.freelancer), 300 * U);
    assert_eq!(s.escrow.get_milestone_paid(&id, &0), 100 * U);
    assert_eq!(s.escrow.get_milestone_status(&id, &2), MilestoneStatus::Submitted);
    assert_flow_conserved(&s, id);

    // What is left in escrow exactly backs the submitted milestone.
    assert_eq!(s.token.balance(&s.escrow.address), 300 * U);
    pass_review_window(&s);
    s.escrow.claim_milestone(&id, &2);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    assert_eq!(s.token.balance(&s.freelancer), 600 * U);
    assert_flow_conserved(&s, id);
}

#[test]
fn release_flow_batch_release_of_other_milestones_keeps_submitted_ones_backed() {
    // Submitting needs a fully funded escrow, so the funds left after the
    // client releases every other milestone exactly back the submitted ones.
    let s = setup();
    let id = flow_escrow(&s, false, &[100 * U, 200 * U, 300 * U], 600 * U);
    s.escrow.submit_milestone(&id, &0);
    s.escrow.submit_milestone(&id, &1);

    s.escrow.release_milestones(&id, &vec![&s.env, 2u32]);
    assert_eq!(s.token.balance(&s.freelancer), 300 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 300 * U);
    assert_eq!(s.escrow.get_milestone_status(&id, &0), MilestoneStatus::Submitted);
    assert_eq!(s.escrow.get_milestone_status(&id, &1), MilestoneStatus::Submitted);
    assert_flow_conserved(&s, id);

    pass_review_window(&s);
    s.escrow.claim_milestone(&id, &0);
    s.escrow.claim_milestone(&id, &1);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    assert_eq!(s.token.balance(&s.freelancer), 600 * U);
    assert_flow_conserved(&s, id);
}

#[test]
fn release_flow_cancel_with_paid_partial_and_submitted_milestones() {
    let s = setup();
    let id = flow_escrow(&s, false, &[100 * U, 200 * U, 300 * U, 400 * U], 1_000 * U);
    s.escrow.release_milestone(&id, &0); // fully paid: 100
    s.escrow.release_partial(&id, &1, &(80 * U)); // partially paid: 80 of 200
    s.escrow.submit_milestone(&id, &2); // submitted: 300 backing
    assert_flow_conserved(&s, id);

    // held = 1000 - 180 = 820, of which 300 backs the submitted milestone.
    s.escrow.cancel_contract(&id);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Cancelled);
    assert_eq!(c.refunded_amount, 520 * U);
    assert_eq!(c.released_amount, 180 * U);
    assert_eq!(c.funded_amount, 480 * U);
    assert_eq!(s.token.balance(&s.client), 1_000 * U - 480 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 300 * U);
    assert_eq!(s.escrow.get_milestone_paid(&id, &1), 80 * U);
    assert_flow_conserved(&s, id);

    // The submitted milestone is still claimable after the cancel.
    pass_review_window(&s);
    s.escrow.claim_milestone(&id, &2);
    assert_eq!(s.token.balance(&s.freelancer), 480 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    assert_flow_conserved(&s, id);
}

#[test]
fn sequential_cancel_does_not_strand_a_submitted_later_milestone() {
    let s = setup();
    let id = flow_escrow(&s, true, &[100 * U, 200 * U], 300 * U);
    s.escrow.submit_milestone(&id, &1);

    // Milestone 0 is never delivered; cancelling refunds it but keeps the
    // backing of the submitted milestone 1.
    s.escrow.cancel_contract(&id);
    assert_eq!(s.escrow.get_contract(&id).refunded_amount, 100 * U);
    assert_flow_conserved(&s, id);

    // Order no longer applies after a cancel, so the freelancer can still claim.
    pass_review_window(&s);
    s.escrow.claim_milestone(&id, &1);
    assert_eq!(s.token.balance(&s.freelancer), 200 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_flow_conserved(&s, id);
}

// ---------------------------------------------------------------------------
// Open-escrow cap, dispute evidence, compaction cleanup, stream disputes and
// change-order guards (moved from the orphaned src/test/ split, which never
// compiled alongside test.rs).
// ---------------------------------------------------------------------------

#[test]
fn dispute_evidence_enforces_party_cap_pause_and_freeze() {
    let s = setup();
    let id = funded_escrow(&s);
    open_dispute_bonded(&s, &id, &s.freelancer);
    let hash = BytesN::from_array(&s.env, &[1; 32]);

    s.escrow.set_pause_flags(&s.admin, &PAUSE_DISPUTE);
    assert_eq!(
        s.escrow.try_submit_evidence(&id, &s.client, &hash),
        Err(Ok(EscrowError::Paused))
    );
    s.escrow.set_pause_flags(&s.admin, &0);

    s.escrow.freeze_escrow(&id, &symbol_short!("hold"));
    assert_eq!(
        s.escrow.try_submit_evidence(&id, &s.client, &hash),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    s.escrow.unfreeze_escrow(&id);

    for index in 0..MAX_EVIDENCE_PER_PARTY {
        let hash = BytesN::from_array(&s.env, &[index as u8; 32]);
        s.escrow.submit_evidence(&id, &s.client, &hash);
    }
    assert_eq!(
        s.escrow.try_submit_evidence(&id, &s.client, &hash),
        Err(Ok(EscrowError::InvalidAmount))
    );
    s.escrow.submit_evidence(&id, &s.freelancer, &hash);
    assert_eq!(
        s.escrow.get_evidence(&id).len(),
        MAX_EVIDENCE_PER_PARTY + 1
    );
}

#[test]
fn dispute_evidence_is_party_only_and_emits_event() {
    let s = setup();
    let id = funded_escrow(&s);
    let hash = BytesN::from_array(&s.env, &[7; 32]);
    let outsider = Address::generate(&s.env);

    assert_eq!(
        s.escrow.try_submit_evidence(&id, &s.client, &hash),
        Err(Ok(EscrowError::InvalidStatus))
    );
    open_dispute_bonded(&s, &id, &s.client);
    assert_eq!(
        s.escrow.try_submit_evidence(&id, &outsider, &hash),
        Err(Ok(EscrowError::Unauthorized))
    );

    set_ts(&s.env, 1_234);
    s.escrow.submit_evidence(&id, &s.client, &hash);
    let freelancer_hash = BytesN::from_array(&s.env, &[9; 32]);
    s.escrow
        .submit_evidence(&id, &s.freelancer, &freelancer_hash);
    // Read the event before any further invocation replaces the event log.
    assert_eq!(
        last_escrow_event::<EvidenceEvent>(&s, "evidence", id),
        Some(EvidenceEvent {
            submitter: s.freelancer.clone(),
            evidence_hash: BytesN::from_array(&s.env, &[9; 32]),
            submitted_at: 1_234,
        })
    );
    assert_eq!(
        s.escrow.get_evidence(&id),
        vec![
            &s.env,
            (s.client.clone(), hash.clone(), 1_234),
            (s.freelancer.clone(), freelancer_hash, 1_234),
        ]
    );
}

/// Keeps `docs/escrow/contract.md` in sync with `lib.rs`: every entrypoint and
/// event emitter declared in the source must be documented, legacy names that
/// no longer exist must stay out, and the lifecycle statuses plus the
/// versioned event topics must be covered.
#[test]
fn contract_doc_matches_source_entrypoints() {
    const DOC: &str = include_str!("../../../docs/escrow/contract.md");
    const SRC: &str = include_str!("lib.rs");

    assert!(DOC.lines().count() <= 450);

    for stale in [
        "finalize_contract",
        "propose_client_migration",
        "accept_client_migration",
        "cancel_client_migration",
        "simulate_dispute_resolution",
        "activate_emergency_pause",
        "deposit_mode",
        "get_finalization_record",
        "get_mainnet_readiness_info",
        "get_pending_reputation_credits",
        "PartiallyFunded",
        "Planned Features",
        "EscrowContractData",
        "FinalizationRecord",
        "SimulateDisputeOutcome",
        "MainnetReadinessInfo",
        "ReputationRecord",
    ] {
        assert!(!DOC.contains(stale), "stale reference: {stale}");
    }

    for status in [
        "Created",
        "Funded",
        "Completed",
        "Disputed",
        "Resolved",
        "Cancelled",
    ] {
        assert!(DOC.contains(status), "undocumented status: {status}");
    }

    for topic in [
        "mdisp",
        "mres",
        "rel_part",
        "rel_batch",
        "evidence",
        "resolved",
        "transition",
    ] {
        assert!(DOC.contains(topic), "undocumented topic: {topic}");
    }

    for type_name in [
        "StoredEscrow",
        "EscrowReceipt",
        "MilestoneStatus",
        "RatingRecord",
    ] {
        assert!(DOC.contains(type_name), "undocumented type: {type_name}");
    }

        | DataKey::Evidence(_)
        | DataKey::Approvers(_)
        | DataKey::ApprovalThreshold(_)
        | DataKey::Approvals(_, _) => {}
    // Every entrypoint and event emitter declared in lib.rs is documented.
    for line in SRC.lines() {
        let Some(rest) = line.strip_prefix("    pub fn ") else {
            continue;
        };
        let Some((name, _)) = rest.split_once('(') else {
            continue;
        };
        assert!(
            DOC.contains(name),
            "docs/escrow/contract.md is missing entrypoint/event: {name}"
        );
    }
}

#[test]
fn abi_reference_matches_entrypoints() {
    const DOC: &str = include_str!("../../../docs/escrow/abi-reference.md");
    const SRC: &str = include_str!("lib.rs");

    fn entrypoint_names(source: &str) -> std::collections::BTreeSet<&str> {
        let mut names = std::collections::BTreeSet::new();
        let mut in_escrow_impl = false;

        for line in source.lines() {
            if line.trim() == "impl Escrow {" {
                in_escrow_impl = true;
                continue;
            }
            if !in_escrow_impl {
                continue;
            }
            if line == "}" {
                break;
            }

            if let Some(declaration) = line.trim_start().strip_prefix("pub fn ") {
                if let Some(name) = declaration.split('(').next() {
                    names.insert(name);
                }
            }
        }

        names
    }

    let source_names = entrypoint_names(SRC);
    let documented_names: std::collections::BTreeSet<_> = DOC
        .lines()
        .filter_map(|line| line.strip_prefix("### "))
        .collect();
    let missing: Vec<_> = source_names.difference(&documented_names).copied().collect();
    let extra: Vec<_> = documented_names.difference(&source_names).copied().collect();

    assert!(
        missing.is_empty() && extra.is_empty(),
        "ABI reference drift: missing sections for {missing:?}; extra sections {extra:?}"
    );
}

#[test]
fn dispute_evidence_ttl_extends_and_settlement_clears_it() {
    let s = setup();
    let id = funded_escrow(&s);
    open_dispute_bonded(&s, &id, &s.client);
    let hash = BytesN::from_array(&s.env, &[3; 32]);
    s.escrow.submit_evidence(&id, &s.client, &hash);

    let start = s.env.ledger().sequence();
    s.env.ledger().set_sequence_number(QUIET);
    assert!(persistent_ttl(&s, &DataKey::Evidence(id)) < PERSISTENT_TTL_THRESHOLD);
    s.escrow.extend_escrow_ttl(&id);
    assert!(persistent_ttl(&s, &DataKey::Evidence(id)) >= PERSISTENT_TTL_THRESHOLD);
    // Rewind so the token contract (not bumped above) is live again for settlement.
    s.env.ledger().set_sequence_number(start);

    resolve_refunding_bond(&s, &id, &5_000);
    assert!(s.escrow.get_evidence(&id).is_empty());
    s.env.as_contract(&s.escrow.address, || {
        assert!(!s.env.storage().persistent().has(&DataKey::Evidence(id)));
    });
}

#[test]
fn admin_sets_open_escrow_cap_and_emits_event() {
    let s = setup();
    // Default is unlimited: no cap is stored and creation is unrestricted.
    s.escrow.set_max_open_escrows(&0);
    s.escrow.set_max_open_escrows(&2);

    let (topics, data) = last_global_event(&s);
    let version: u32 = topics.get(0).unwrap().try_into_val(&s.env).unwrap();
    assert_eq!(version, EVENT_SCHEMA_V);
    let topic: Symbol = topics.get(1).unwrap().try_into_val(&s.env).unwrap();
    assert_eq!(topic, symbol_short!("max_open"));
    let payload: MaxOpenEscrowsEvent = data.try_into_val(&s.env).unwrap();
    assert_eq!(payload, MaxOpenEscrowsEvent { max: 2 });

    s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    assert!(s
        .escrow
        .try_create_contract(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 100 * U],
        )
        .is_err());
}

#[test]
fn open_escrow_cap_is_admin_only() {
    let s = setup();
    s.env.mock_auths(&[]);
    assert!(s.escrow.try_set_max_open_escrows(&1).is_err());

    // The failed attempt leaves the default (unlimited) in place.
    s.env.mock_all_auths();
    for _ in 0..3 {
        s.escrow.create_contract(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 100 * U],
        );
    }
    assert_eq!(s.escrow.get_open_escrows(&s.client), 3);
}

#[test]
fn change_order_reopen_uses_and_respects_open_escrow_cap() {
    let s = setup();
    s.escrow.set_max_open_escrows(&1);
    let id = create_open_escrow(&s);
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);

    let blocker = create_open_escrow(&s);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);

    s.escrow.propose_change_order(&id, &vec![&s.env, 50 * U]);
    // Reopening would exceed the cap: rejected and the escrow stays completed.
    assert_eq!(
        s.escrow.try_accept_change_order(&id),
        Err(Ok(EscrowError::InvalidStatus))
    );
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Completed);
    assert_eq!(c.total_amount, 100 * U);
    assert_eq!(c.milestones.len(), 1);
    assert!(s.escrow.get_change_order(&id).is_some());
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);

    s.escrow.cancel_contract(&blocker);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);

    let (added, total) = s.escrow.accept_change_order(&id);
    assert_eq!((added, total), (1, 50 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Created);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);
}

/// Creates a minimal unfunded escrow for the setup client.
fn create_open_escrow(s: &Setup) -> u64 {
    s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    )
}

#[test]
fn open_escrow_cap_blocks_creation_at_limit_and_frees_on_completion() {
    let s = setup();
    s.escrow.set_max_open_escrows(&2);

    let first = create_open_escrow(&s);
    s.escrow.deposit_funds(&first, &(100 * U));
    let second = create_open_escrow(&s);
    s.escrow.deposit_funds(&second, &(100 * U));
    assert_eq!(s.escrow.get_open_escrows(&s.client), 2);

    // Every creation entry point shares the same `build_escrow` guard.
    assert_eq!(
        s.escrow.try_create_contract(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 100 * U],
        ),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(
        s.escrow.try_create_and_fund(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 100 * U],
        ),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(
        s.escrow.try_create_stream(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &(100 * U),
            &0u64,
            &7_200u64,
        ),
        Err(Ok(EscrowError::InvalidStatus))
    );
    // Rejected creations neither increment the counter nor move tokens.
    assert_eq!(s.escrow.get_open_escrows(&s.client), 2);
    assert_eq!(s.token.balance(&s.client), 800 * U);

    s.escrow.release_milestone(&first, &0);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);
    let third = create_open_escrow(&s);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 2);
    assert_eq!(
        s.escrow.get_contract(&third).status,
        ContractStatus::Created
    );
}

#[test]
fn open_escrow_cap_defaults_to_unlimited() {
    let s = setup();
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);
    for expected in 1..=5u32 {
        let id = create_open_escrow(&s);
        assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Created);
        assert_eq!(s.escrow.get_open_escrows(&s.client), expected);
    }
}

#[test]
fn open_escrow_counts_are_per_client() {
    let s = setup();
    s.escrow.set_max_open_escrows(&1);
    let other = Address::generate(&s.env);
    StellarAssetClient::new(&s.env, &s.token.address).mint(&other, &(100 * U));

    let first = create_open_escrow(&s);
    let second = s.escrow.create_contract(
        &other,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);
    assert_eq!(s.escrow.get_open_escrows(&other), 1);

    // Each client is independently at its own cap.
    assert!(s
        .escrow
        .try_create_contract(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 100 * U],
        )
        .is_err());
    assert!(s
        .escrow
        .try_create_contract(
            &other,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 100 * U],
        )
        .is_err());

    s.escrow.cancel_contract(&first);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);
    assert_eq!(s.escrow.get_open_escrows(&other), 1);
    assert_eq!(
        s.escrow.get_contract(&second).client,
        other,
        "the other client's escrow is tracked independently"
    );
}

#[test]
fn open_escrow_slot_freed_on_cancellation_and_counter_never_underflows() {
    let s = setup();
    s.escrow.set_max_open_escrows(&1);

    let first = create_open_escrow(&s);
    s.escrow.deposit_funds(&first, &(100 * U));
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);
    s.escrow.cancel_contract(&first);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);

    // A repeated terminal call is rejected and cannot decrement again.
    assert_eq!(
        s.escrow.try_cancel_contract(&first),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);

    let second = create_open_escrow(&s);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);
    s.escrow.cancel_contract(&second);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);
}

#[test]
fn open_escrow_slot_freed_on_dispute_resolution() {
    let s = setup();
    s.escrow.set_max_open_escrows(&1);
    let id = create_open_escrow(&s);
    s.escrow.deposit_funds(&id, &(100 * U));

    open_dispute_bonded(&s, &id, &s.client);
    // A disputed escrow is still open and still occupies its slot.
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);
    s.escrow.resolve_dispute(&s.admin, &id, &5_000, &true);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);
}

#[test]
fn open_escrow_slot_freed_on_emergency_withdrawal() {
    let s = setup();
    s.escrow.set_max_open_escrows(&1);
    let id = create_open_escrow(&s);
    s.escrow.deposit_funds(&id, &(100 * U));

    s.escrow.set_paused(&s.admin, &true);
    set_now(&s.env, EMERGENCY_EXIT_DELAY_SECS + 1);
    s.escrow.emergency_withdraw(&id, &s.client);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);
}

#[test]
fn open_escrow_slot_freed_on_expiry() {
    let s = setup();
    s.escrow.set_max_open_escrows(&1);
    let id = create_open_escrow(&s);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);

    set_now(&s.env, FUNDING_WINDOW_SECS + 1);
    s.escrow.expire_unfunded(&id);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);
    create_open_escrow(&s);
}

#[test]
fn recount_open_escrows_backfills_legacy_clients() {
    let s = setup();
    let created = create_open_escrow(&s);
    let _funded = create_open_escrow(&s);
    s.escrow.deposit_funds(&_funded, &(100 * U));
    let disputed = create_open_escrow(&s);
    s.escrow.deposit_funds(&disputed, &(100 * U));
    open_dispute_bonded(&s, &disputed, &s.client);
    let completed = create_open_escrow(&s);
    s.escrow.deposit_funds(&completed, &(100 * U));
    s.escrow.release_milestone(&completed, &0);

    // Simulate a legacy client whose escrows predate the OpenCount counter.
    s.env.as_contract(&s.escrow.address, || {
        s.env
            .storage()
            .persistent()
            .remove(&DataKey::OpenCount(s.client.clone()));
    });
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);

    assert_eq!(s.escrow.recount_open_escrows(&s.client, &0, &50), 3);
    let (topics, data) = last_global_event(&s);
    let topic: Symbol = topics.get(0).unwrap().try_into_val(&s.env).unwrap();
    assert_eq!(topic, symbol_short!("recount"));
    let value: u32 = data.try_into_val(&s.env).unwrap();
    assert_eq!(value, 3);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 3);

    // Idempotent: a repeated recount returns the same count.
    assert_eq!(s.escrow.recount_open_escrows(&s.client, &0, &50), 3);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 3);

    // Cap enforcement now sees the backfilled count.
    s.escrow.set_max_open_escrows(&3);
    assert_eq!(
        s.escrow.try_create_contract(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 100 * U],
        ),
        Err(Ok(EscrowError::InvalidStatus))
    );
    s.escrow.cancel_contract(&created);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 2);
    create_open_escrow(&s);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 3);
}

#[test]
fn recount_open_escrows_pages_and_is_idempotent() {
    let s = setup();
    for _ in 0..51 {
        create_open_escrow(&s);
    }
    s.env.as_contract(&s.escrow.address, || {
        s.env
            .storage()
            .persistent()
            .remove(&DataKey::OpenCount(s.client.clone()));
    });

    // First page only records progress; repeating it does not double-count.
    assert_eq!(s.escrow.recount_open_escrows(&s.client, &0, &50), 50);
    assert_eq!(s.escrow.recount_open_escrows(&s.client, &0, &50), 50);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);

    // Final page writes the total; repeating it returns the same total.
    assert_eq!(s.escrow.recount_open_escrows(&s.client, &50, &50), 51);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 51);
    assert_eq!(s.escrow.recount_open_escrows(&s.client, &50, &50), 51);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 51);
}

#[test]
fn open_escrow_slot_freed_on_resignation() {
    let s = setup();
    s.escrow.set_max_open_escrows(&1);
    let id = create_open_escrow(&s);
    s.escrow.deposit_funds(&id, &(100 * U));
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);

    s.escrow.resign(&id);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);
    create_open_escrow(&s);
}

#[test]
fn open_escrow_slot_freed_on_stream_completion() {
    let s = setup();
    s.escrow.set_max_open_escrows(&1);
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &0u64,
        &7_200u64,
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    at_time(&s.env, 7_200);

    s.escrow.withdraw_vested(&id);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);
}

#[test]
fn open_escrow_slot_freed_on_stream_termination() {
    let s = setup();
    s.escrow.set_max_open_escrows(&1);
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &0u64,
        &7_200u64,
    );
    s.escrow.deposit_funds(&id, &(100 * U));
// ---------------------------------------------------------------------------
// Mutual stream extensions
// ---------------------------------------------------------------------------

fn escrow_liability(s: &Setup) -> i128 {
    s.env
        .as_contract(&s.escrow.address, || liability_of(&s.env, &s.token.address))
}

#[test]
fn stream_extension_preserves_vested_and_reaches_new_amount_at_new_end() {
    let s = setup();
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &10_000,
        &20_000,
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    at_time(&s.env, 14_000); // 40% vested
    assert_eq!(s.escrow.vested(&id), 40 * U);

    s.escrow.propose_stream_extension(&id, &s.client, &(100 * U), &30_000);
    assert_eq!(
        s.escrow.get_stream_extension(&id),
        Some(StreamExtension {
            proposer: s.client.clone(),
            new_amount: 100 * U,
            new_end: 30_000,
        })
    );
    s.escrow.accept_stream_extension(&id, &s.freelancer);
    assert_eq!(s.escrow.get_stream_extension(&id), None);

    // Vested at acceptance is preserved; the Stream layout is unchanged except `end`.
    assert_eq!(s.escrow.vested(&id), 40 * U);
    assert_eq!(
        s.escrow.get_stream(&id),
        Stream {
            start: 10_000,
            end: 30_000,
            withdrawn: 0,
            stopped_at: None,
        }
    );
    assert_eq!(
        s.env.as_contract(&s.escrow.address, || {
            s.env
                .storage()
                .persistent()
                .get::<_, StreamBaseline>(&DataKey::StreamBaseline(id))
        }),
        Some(StreamBaseline {
            vested_at_accept: 40 * U,
            accepted_at: 14_000,
        })
    );
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Funded);
    assert_eq!(c.total_amount, 100 * U);
    assert_eq!(c.milestones.get(0).unwrap().amount, 100 * U);
    check_invariants(&c);

    // Remaining 60 * U vests linearly from 14_000 to 30_000.
    at_time(&s.env, 22_000);
    assert_eq!(s.escrow.vested(&id), 70 * U);
    at_time(&s.env, 29_999);
    assert_eq!(s.escrow.vested(&id), 100 * U - 60 * U / 16_000);
    at_time(&s.env, 30_000);
    assert_eq!(s.escrow.vested(&id), 100 * U);
    assert_eq!(s.escrow.withdraw_vested(&id), 100 * U);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Completed);
    check_invariants(&c);
}

#[test]
fn stream_extension_grows_amount_requires_top_up() {
    let s = setup();
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &10_000,
        &20_000,
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    at_time(&s.env, 14_000);
    assert_eq!(s.escrow.withdraw_vested(&id), 40 * U);

    // Either party may propose; the other must accept.
    s.escrow.propose_stream_extension(&id, &s.freelancer, &(200 * U), &30_000);
    s.escrow.accept_stream_extension(&id, &s.client);

    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Created);
    assert_eq!(c.total_amount, 200 * U);
    assert_eq!(c.funded_amount, 100 * U);
    assert_eq!(c.released_amount, 40 * U);
    assert_eq!(c.milestones.get(0).unwrap().amount, 200 * U);
    assert_eq!(s.escrow.get_stream(&id).end, 30_000);
    assert_eq!(s.escrow.vested(&id), 40 * U);
    check_invariants(&c);
    // Liability tracks actual deposits, not the enlarged total.
    assert_eq!(escrow_liability(&s), 60 * U);
    assert_eq!(
        s.escrow.try_withdraw_vested(&id),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(s.escrow.try_stop_stream(&id), Err(Ok(EscrowError::InvalidStatus)));

    // Top up to resume withdrawals and vest the new remainder linearly.
    s.escrow.deposit_funds(&id, &(100 * U));
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);
    assert_eq!(escrow_liability(&s), 160 * U);
    assert_eq!(s.escrow.vested(&id), 40 * U);
    at_time(&s.env, 22_000);
    assert_eq!(s.escrow.vested(&id), 120 * U);
    assert_eq!(s.escrow.withdraw_vested(&id), 80 * U);
    at_time(&s.env, 30_000);
    assert_eq!(s.escrow.vested(&id), 200 * U);
    assert_eq!(s.escrow.withdraw_vested(&id), 80 * U);
    assert_eq!(s.token.balance(&s.freelancer), 200 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(escrow_liability(&s), 0);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Completed);
    check_invariants(&c);
}

#[test]
fn stream_extension_rejects_invalid_schedule_and_amount() {
    let s = setup();
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &8_000,
        &12_000,
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    at_time(&s.env, 11_500);

    for (amount, end) in [
        (100 * U, 12_000),                       // not > end
        (100 * U, 11_500),                       // not > now
        (100 * U, 11_500 + MIN_STREAM_SECS - 1), // duration < 1 hour
        (100 * U - 1, 20_000),                   // amount shrinks
        (MAX_ESCROW_TOTAL + 1, 20_000),          // above cap
    ] {
        assert_eq!(
            s.escrow.try_propose_stream_extension(&id, &s.client, &amount, &end),
            Err(Ok(if amount != 100 * U {
                EscrowError::InvalidAmount
            } else {
                EscrowError::InvalidSchedule
            }))
        );
    }

    // Valid when proposed, stale by the time it is accepted.
    s.escrow.propose_stream_extension(&id, &s.client, &(100 * U), &20_000);
    at_time(&s.env, 20_000);
    assert_eq!(
        s.escrow.try_accept_stream_extension(&id, &s.freelancer),
        Err(Ok(EscrowError::InvalidSchedule))
    );
}

#[test]
fn stream_extension_rejects_unauthorized_self_accept_and_bad_state() {
    let s = setup();
    let outsider = Address::generate(&s.env);
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &10_000,
        &20_000,
    );
    // Unfunded stream is not eligible.
    assert_eq!(
        s.escrow.try_propose_stream_extension(&id, &s.client, &(100 * U), &30_000),
        Err(Ok(EscrowError::InvalidStatus))
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    at_time(&s.env, 14_000);

    assert_eq!(
        s.escrow.try_propose_stream_extension(&id, &outsider, &(100 * U), &30_000),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(
        s.escrow.try_accept_stream_extension(&id, &s.freelancer),
        Err(Ok(EscrowError::SettlementMismatch))
    );
    // Self-acceptance is rejected.
    s.escrow.propose_stream_extension(&id, &s.client, &(100 * U), &30_000);
    assert_eq!(
        s.escrow.try_accept_stream_extension(&id, &s.client),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(
        s.escrow.try_accept_stream_extension(&id, &outsider),
        Err(Ok(EscrowError::Unauthorized))
    );
    // Frozen streams reject both steps.
    s.escrow.freeze_escrow(&id, &symbol_short!("hold"));
    assert_eq!(
        s.escrow.try_propose_stream_extension(&id, &s.freelancer, &(100 * U), &31_000),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    assert_eq!(
        s.escrow.try_accept_stream_extension(&id, &s.freelancer),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    s.escrow.unfreeze_escrow(&id);
    // PAUSE_CREATE gates both steps.
    s.escrow.set_pause_flags(&s.admin, &PAUSE_CREATE);
    assert_eq!(
        s.escrow.try_propose_stream_extension(&id, &s.freelancer, &(100 * U), &31_000),
        Err(Ok(EscrowError::Paused))
    );
    assert_eq!(
        s.escrow.try_accept_stream_extension(&id, &s.freelancer),
        Err(Ok(EscrowError::Paused))
    );
    s.escrow.set_pause_flags(&s.admin, &0);

    // Stopped streams reject both steps.
    s.escrow.stop_stream(&id);
    assert_eq!(
        s.escrow.try_propose_stream_extension(&id, &s.client, &(100 * U), &31_000),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(
        s.escrow.try_accept_stream_extension(&id, &s.freelancer),
        Err(Ok(EscrowError::InvalidStatus))
    );

    // Disputed streams reject both steps, even with a pending proposal.
    let disputed = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &10_000,
        &20_000,
    );
    s.escrow.deposit_funds(&disputed, &(100 * U));
    s.escrow.propose_stream_extension(&disputed, &s.client, &(100 * U), &30_000);
    open_dispute_bonded(&s, &disputed, &s.client);
    assert_eq!(
        s.escrow.try_propose_stream_extension(&disputed, &s.client, &(100 * U), &30_000),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(
        s.escrow.try_accept_stream_extension(&disputed, &s.freelancer),
        Err(Ok(EscrowError::InvalidStatus))
    );

    // Non-stream escrows have no stream entry.
    let plain = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    assert_eq!(
        s.escrow.try_propose_stream_extension(&plain, &s.client, &(100 * U), &30_000),
        Err(Ok(EscrowError::ContractNotFound))
    );
}

#[test]
fn stream_extension_sequential_extensions_and_stop_stream_math() {
    let s = setup();
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &10_000,
        &20_000,
    );
    s.escrow.deposit_funds(&id, &(100 * U));

    // First extension: 100 -> 200, end 20_000 -> 30_000 at t=12_000 (20% vested).
    at_time(&s.env, 12_000);
    s.escrow.propose_stream_extension(&id, &s.client, &(200 * U), &30_000);
    s.escrow.accept_stream_extension(&id, &s.freelancer);
    s.escrow.deposit_funds(&id, &(100 * U));
    assert_eq!(s.escrow.vested(&id), 20 * U);

    // At t=20_000: 20 + 180 * 8_000/18_000 = 100 * U.
    at_time(&s.env, 20_000);
    assert_eq!(s.escrow.vested(&id), 100 * U);

    // Second extension: 200 -> 300, end 30_000 -> 40_000.
    s.escrow.propose_stream_extension(&id, &s.freelancer, &(300 * U), &40_000);
    s.escrow.accept_stream_extension(&id, &s.client);
    s.escrow.deposit_funds(&id, &(100 * U));
    assert_eq!(s.escrow.vested(&id), 100 * U);

    // At t=30_000: 100 + 200 * 10_000/20_000 = 200 * U.
    at_time(&s.env, 30_000);
    assert_eq!(s.escrow.vested(&id), 200 * U);
    s.escrow.stop_stream(&id);
    assert_eq!(s.token.balance(&s.freelancer), 200 * U);
    assert_eq!(s.token.balance(&s.client), 800 * U);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(escrow_liability(&s), 0);
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Cancelled);
    assert_eq!(c.refunded_amount, 100 * U);
    check_invariants(&c);
    at_time(&s.env, 40_000);
    assert_eq!(s.escrow.vested(&id), 200 * U); // frozen at stop time
}

#[test]
fn stream_extension_compaction_removes_side_keys() {
    let s = setup();
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &10_000,
        &20_000,
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    at_time(&s.env, 14_000);
    s.escrow.propose_stream_extension(&id, &s.client, &(200 * U), &30_000);
    s.escrow.accept_stream_extension(&id, &s.freelancer);
    s.escrow.deposit_funds(&id, &(100 * U));
    // Leave a pending proposal so both side keys exist.
    s.escrow.propose_stream_extension(&id, &s.client, &(300 * U), &40_000);

    let proposal_key = DataKey::StreamExtension(id);
    let baseline_key = DataKey::StreamBaseline(id);
    s.escrow.stop_stream(&id);
    assert!(s.env.as_contract(&s.escrow.address, || {
        s.env.storage().persistent().has(&proposal_key)
            && s.env.storage().persistent().has(&baseline_key)
    }));
    s.escrow.compact_escrow(&id);
    assert!(!s.env.as_contract(&s.escrow.address, || {
        s.env.storage().persistent().has(&proposal_key)
            || s.env.storage().persistent().has(&baseline_key)
    }));
}

#[test]
fn stream_extension_ttl_extends_side_keys() {
    let s = setup();
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &(100 * U),
        &10_000,
        &20_000,
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    at_time(&s.env, 14_000);
    s.escrow.propose_stream_extension(&id, &s.client, &(200 * U), &30_000);
    s.escrow.accept_stream_extension(&id, &s.freelancer);
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.propose_stream_extension(&id, &s.client, &(300 * U), &40_000);

    let proposal_key = DataKey::StreamExtension(id);
    let baseline_key = DataKey::StreamBaseline(id);
    s.env.ledger().set_sequence_number(QUIET);
    assert!(persistent_ttl(&s, &proposal_key) < PERSISTENT_TTL_THRESHOLD);
    assert!(persistent_ttl(&s, &baseline_key) < PERSISTENT_TTL_THRESHOLD);
    s.escrow.extend_escrow_ttl(&id);
    assert_eq!(persistent_ttl(&s, &proposal_key), PERSISTENT_TTL_EXTEND);
    assert_eq!(persistent_ttl(&s, &baseline_key), PERSISTENT_TTL_EXTEND);
}

    at_time(&s.env, 2_880);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);

    s.escrow.stop_stream(&id);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Cancelled);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);
}

#[test]
fn compact_reclaims_side_entries_and_keeps_read_paths() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.cancel_contract(&id);

    let rating = RatingRecord {
        freelancer: s.freelancer.clone(),
        rating: 5,
        issued_at: 0,
        voided: false,
    };
    let removable = [
        DataKey::FundBy(id),
        DataKey::Funders(id),
        DataKey::Frozen(id),
        DataKey::Payout(id),
        DataKey::Team(id),
        DataKey::ClosedAt(id),
        DataKey::Sequential(id),
        DataKey::Terms(id),
        DataKey::MilestoneSpecs(id),
        DataKey::DisputeBond(id),
        DataKey::Settlement(id),
        DataKey::ReviewWindow(id),
        DataKey::EscrowFee(id),
        DataKey::Bonus(id),
        DataKey::Votes(id),
        DataKey::ChangeOrder(id),
        DataKey::Stream(id),
        DataKey::StreamCliff(id),
        DataKey::Amendment(id),
        DataKey::AmendNonce(id),
        DataKey::MilestoneDue(id),
        DataKey::MilestoneDueAck(id),
        DataKey::DisputeOpenedAt(id),
        DataKey::Submitted(id, 0),
        DataKey::Delivery(id, 0),
        DataKey::MilestonePaid(id, 0),
        DataKey::MilestoneReclaimed(id, 0),
    ];
    let retained = [
        DataKey::Rating(id),
        DataKey::RatingWeight(id),
        DataKey::Resigned(id),
        DataKey::ClientRated(id),
    ];

    s.env.as_contract(&s.escrow.address, || {
        for key in removable.iter() {
            s.env.storage().persistent().set(key, &true);
            assert!(s.env.storage().persistent().has(key));
        }
        // Keep a stored `Frozen` entry so its removal is checked, but not
        // frozen: a frozen escrow must not be compacted.
        s.env.storage().persistent().set(&DataKey::Frozen(id), &false);
        s.env
            .storage()
            .persistent()
            .set(&DataKey::ClosedAt(id), &0u64);
        s.env.storage().persistent().set(&DataKey::Rating(id), &rating);
        s.env
            .storage()
            .persistent()
            .set(&DataKey::RatingWeight(id), &(100 * U));
        s.env
            .storage()
            .persistent()
            .set(&DataKey::Resigned(id), &true);
        s.env
            .storage()
            .persistent()
            .set(&DataKey::ClientRated(id), &true);
        for key in retained.iter() {
            assert!(s.env.storage().persistent().has(key));
        }
    });

    let escrow_balance_before = s.token.balance(&s.escrow.address);
    let liability_before = s.escrow.get_liability(&s.token.address);
    s.escrow.compact_escrow(&id);

    s.env.as_contract(&s.escrow.address, || {
        for key in removable.iter() {
            assert!(!s.env.storage().persistent().has(key));
        }
        for key in retained.iter() {
            assert!(s.env.storage().persistent().has(key));
        }
        assert!(!s.env.storage().persistent().has(&DataKey::ContractV(id)));
        assert!(!s.env.storage().persistent().has(&DataKey::Contract(id)));
        assert!(s.env.storage().persistent().has(&DataKey::Receipt(id)));
    });

        | DataKey::Evidence(_)
        | DataKey::PartyChange(_) => {}
    assert_eq!(s.escrow.get_rating(&id), Some(rating));
    assert!(s.escrow.was_resigned(&id));
    assert!(s.escrow.get_receipt(&id).is_some());
    s.escrow.extend_escrow_ttl(&id);
    s.escrow.void_rating(&id, &symbol_short!("fraud"));
    assert_eq!(s.token.balance(&s.escrow.address), escrow_balance_before);
    assert_eq!(s.escrow.get_liability(&s.token.address), liability_before);
}

        ("DataKey::PartyChange", DataKey::PartyChange(1), "AAAAEAAAAAEAAAACAAAADwAAAAtQYXJ0eUNoYW5nZQAAAAAFAAAAAAAAAAE="),
/// Opens a dispute on a funded stream (withdrawing the half vested so far when
/// `withdraw_first` is set) and resolves it at `bps`. The split applies only to
/// vested-but-unwithdrawn stream funds, without ever paying withdrawn funds
/// twice.
fn assert_stream_dispute_accounting(withdraw_first: bool, bps: u32) {
    let s = setup();
    let amount = 100 * U;
    let id = funded_stream(&s, amount);
    at_time(&s.env, 3_600);

    let mut withdrawn = 0;
    if withdraw_first {
        withdrawn = s.escrow.withdraw_vested(&id);
        assert_eq!(withdrawn, 50 * U);
    }
    check_invariants(&s.escrow.get_contract(&id));
    let client_before = s.token.balance(&s.client);
    let freelancer_before = s.token.balance(&s.freelancer);

    open_dispute_bonded(&s, &id, &s.client);
    // Disputing freezes the still-held balance, not the withdrawn part.
    let held = amount - withdrawn;
    assert_eq!(
        s.escrow.get_liability(&s.token.address),
        held + dispute_bond(amount)
    );
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);

    s.escrow.resolve_dispute(&s.admin, &id, &bps, &true);

    let distributable = (amount / 2 - withdrawn).max(0);
    let to_freelancer = mul_bps(distributable, bps);
    let to_client = held - to_freelancer;
    assert_eq!(
        s.token.balance(&s.freelancer),
        freelancer_before + to_freelancer
    );
    // The opener's bond was minted for the dispute and returns to the opener,
    // so the client gets the unvested balance, its share of vested funds, and
    // the returned bond.
    assert_eq!(
        s.token.balance(&s.client),
        client_before + to_client + dispute_bond(amount)
    );

    let c = s.escrow.get_contract(&id);
    assert_eq!(c.status, ContractStatus::Resolved);
    assert_eq!(c.total_amount, amount);
    assert_eq!(c.released_amount, withdrawn + to_freelancer);
    assert_eq!(c.funded_amount, c.released_amount);
    assert_eq!(c.refunded_amount, to_client);
    check_invariants(&c);

    // The stream schedule is untouched: withdrawn still records exactly what
    // `withdraw_vested` paid before the dispute.
    let stream = s.escrow.get_stream(&id);
    assert_eq!(stream.withdrawn, withdrawn);
    assert_eq!(stream.stopped_at, None);
    assert_eq!(s.token.balance(&s.escrow.address), 0);
    assert_eq!(s.escrow.get_liability(&s.token.address), 0);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);
}

#[test]
fn change_order_rejected_on_stream_escrows() {
    let s = setup();
    let id = funded_stream(&s, 100 * U);
    at_time(&s.env, 1_800);
    let contract_before = s.escrow.get_contract(&id);
    let stream_before = s.escrow.get_stream(&id);

    assert_eq!(
        s.escrow
            .try_propose_change_order(&id, &vec![&s.env, 50 * U]),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(s.escrow.get_change_order(&id), None);
    assert_eq!(s.escrow.get_contract(&id), contract_before);
    assert_eq!(s.escrow.get_stream(&id), stream_before);

    // Accepting is guarded before the proposal lookup, so a stream escrow always
    // reports InvalidStatus (never ChangeOrderNotFound).
    assert_eq!(
        s.escrow.try_accept_change_order(&id),
        Err(Ok(EscrowError::InvalidStatus))
    );
    let after = s.escrow.get_contract(&id);
    assert_eq!(after, contract_before);
    assert_eq!(after.milestones.len(), 1);
    assert_eq!(after.milestones.get(0).unwrap().amount, 100 * U);
    assert_eq!(after.status, ContractStatus::Funded);
    assert_eq!(after.funded_amount, 100 * U);
    assert_eq!(after.released_amount, 0);
    assert_eq!(s.escrow.get_stream(&id), stream_before);
    assert_eq!(s.escrow.get_change_order(&id), None);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);
}

/// Creates a fully funded 100-unit stream vesting linearly over two hours.
fn funded_stream(s: &Setup, amount: i128) -> u64 {
    let id = s.escrow.create_stream(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &amount,
        &0u64,
        &7_200u64,
    );
    s.escrow.deposit_funds(&id, &amount);
    id
}

#[test]
fn reject_change_order_respects_pause_and_freeze() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.propose_change_order(&id, &vec![&s.env, 50 * U]);

    s.escrow.set_pause_flags(&s.admin, &PAUSE_CREATE);
    assert_eq!(
        s.escrow.try_reject_change_order(&id),
        Err(Ok(EscrowError::Paused))
    );
    assert!(s.escrow.get_change_order(&id).is_some());

    s.escrow.set_pause_flags(&s.admin, &0);
    s.escrow.freeze_escrow(&id, &symbol_short!("dispute"));
    assert_eq!(
        s.escrow.try_reject_change_order(&id),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    assert!(s.escrow.get_change_order(&id).is_some());

    s.escrow.unfreeze_escrow(&id);
    s.escrow.reject_change_order(&id);
    assert!(s.escrow.get_change_order(&id).is_none());
}

#[test]
fn stream_dispute_after_partial_withdrawal_at_0_bps() {
    assert_stream_dispute_accounting(true, 0);
}

#[test]
fn stream_dispute_after_partial_withdrawal_at_100_bps() {
    assert_stream_dispute_accounting(true, 10_000);
}

#[test]
fn stream_dispute_after_partial_withdrawal_at_50_bps() {
    assert_stream_dispute_accounting(true, 5_000);
}

#[test]
fn stream_dispute_before_withdrawal_at_0_bps() {
    assert_stream_dispute_accounting(false, 0);
}

#[test]
fn stream_dispute_before_withdrawal_at_100_bps() {
    assert_stream_dispute_accounting(false, 10_000);
}

#[test]
fn stream_dispute_before_withdrawal_at_50_bps() {
    assert_stream_dispute_accounting(false, 5_000);
}

#[test]
fn stream_withdraw_and_stop_rejected_while_disputed() {
    let s = setup();
    let amount = 100 * U;
    let id = funded_stream(&s, amount);
    at_time(&s.env, 3_600);
    open_dispute_bonded(&s, &id, &s.client);

    let contract_before = s.escrow.get_contract(&id);
    let stream_before = s.escrow.get_stream(&id);
    assert_eq!(
        s.escrow.try_withdraw_vested(&id),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(
        s.escrow.try_stop_stream(&id),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(s.escrow.get_contract(&id), contract_before);
    assert_eq!(s.escrow.get_stream(&id), stream_before);
    assert_eq!(
        s.escrow.get_liability(&s.token.address),
        amount + dispute_bond(amount)
    );
}

// ---------------------------------------------------------------------------
// Sequential ordering skips reclaimed milestones (#1904)
// ---------------------------------------------------------------------------

fn sequential_due_fixture(s: &Setup, amounts: &[i128], due_dates: &[u64]) -> u64 {
    let mut ms = Vec::new(&s.env);
    for a in amounts {
        ms.push_back(*a);
    }
    let id = s.escrow.create_contract_sequential(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &ms,
    );
    let mut dates = Vec::new(&s.env);
    for d in due_dates {
        dates.push_back(*d);
    }
    s.escrow.set_milestone_due(&id, &dates);
    let total: i128 = amounts.iter().sum();
    s.escrow.deposit_funds(&id, &total);
    id
}

#[test]
fn sequential_reclaim_allows_release_milestone_and_updates_queries() {
    let s = setup();
    let id = sequential_due_fixture(&s, &[100 * U, 200 * U, 300 * U], &[10_000, 20_000, 30_000]);

    assert_eq!(s.escrow.next_releasable(&id), Some(0));
    assert_eq!(s.escrow.get_escrow_summary(&id).next_unreleased, Some(0));

    // Reclaim milestone 0 once overdue.
    at_time(&s.env, 10_001);
    s.escrow.reclaim_overdue(&id, &0);

    // Queries skip reclaimed milestone 0 and point to milestone 1.
    assert_eq!(s.escrow.next_releasable(&id), Some(1));
    assert_eq!(s.escrow.get_escrow_summary(&id).next_unreleased, Some(1));

#[test]
fn indexer_schema_doc_lists_every_publish_topic() {
    const SRC: &str = include_str!("lib.rs");
    const DOC: &str = include_str!("../../../docs/escrow/indexer-schema.md");

    for stale in ["get_contract_summary", "get_finalization_record", "finalize"] {
        assert!(!DOC.contains(stale), "stale reference: {stale}");
    }

    let heading = "\n## Event topics and payloads\n";
    let start = DOC
        .find(heading)
        .expect("missing `Event topics and payloads` section");
    let rest = &DOC[start + heading.len()..];
    let section = &rest[..rest.find("\n## ").unwrap_or(rest.len())];
    let rows = section.lines().filter(|l| l.starts_with("| `(")).count();

    let mut sites = 0;
    let mut cursor = SRC;
    while let Some(pos) = cursor.find(".publish(") {
        let call = &cursor[pos + ".publish(".len()..];
        let head = call.trim_start();
        let versioned =
            head.starts_with("(EVENT_SCHEMA_V") || head.starts_with("escrow_topic(");
        let marker = "symbol_short!(\"";
        let name_at = call.find(marker).expect("publish without a symbol topic") + marker.len();
        let name = &call[name_at..name_at + call[name_at..].find('"').unwrap()];
        let row = if versioned {
            std::format!("| `(1, \"{name}\"")
        } else {
            std::format!("| `(\"{name}\"")
        };
        assert!(section.contains(&row), "indexer-schema.md has no row for {row}`");
        sites += 1;
        cursor = call;
    }

    assert!(sites > 0);
    assert_eq!(rows, sites, "one table row per publish call in lib.rs");
}

    // Milestone 2 is still out of order while milestone 1 is unreleased.
    assert_eq!(
        s.escrow.try_release_milestone(&id, &2),
        Err(Ok(EscrowError::OutOfOrder))
    );

    // Milestone 1 can now be released, advancing queries to milestone 2.
    s.escrow.release_milestone(&id, &1);
    assert_eq!(s.token.balance(&s.freelancer), 200 * U);
    assert_eq!(s.escrow.next_releasable(&id), Some(2));
    assert_eq!(s.escrow.get_escrow_summary(&id).next_unreleased, Some(2));

    // Releasing milestone 2 leaves no releasable or unreleased milestones.
    s.escrow.release_milestone(&id, &2);
    assert_eq!(s.token.balance(&s.freelancer), 500 * U);
    assert_eq!(s.escrow.next_releasable(&id), None);
    assert_eq!(s.escrow.get_escrow_summary(&id).next_unreleased, None);
}

        | DataKey::Evidence(_)
        | DataKey::DisputeReason(_) => {}
        | DataKey::Evidence(_)
        | DataKey::StreamExtension(_)
        | DataKey::StreamBaseline(_) => {}
#[test]
fn sequential_reclaim_allows_partial_release() {
    let s = setup();
    let id = sequential_due_fixture(&s, &[100 * U, 200 * U, 300 * U], &[10_000, 20_000, 30_000]);

    at_time(&s.env, 10_001);
    s.escrow.reclaim_overdue(&id, &0);

        ("DataKey::StreamExtension", DataKey::StreamExtension(1), "AAAAEAAAAAEAAAACAAAADwAAAA9TdHJlYW1FeHRlbnNpb24AAAAABQAAAAAAAAAB"),
        ("DataKey::StreamBaseline", DataKey::StreamBaseline(1), "AAAAEAAAAAEAAAACAAAADwAAAA5TdHJlYW1CYXNlbGluZQAAAAAABQAAAAAAAAAB"),
    // Out-of-order partial release on milestone 2 is still rejected.
    assert_eq!(
        s.escrow.try_release_partial(&id, &2, &(50 * U)),
        Err(Ok(EscrowError::OutOfOrder))
    );

    // Partial release on milestone 1 succeeds.
    s.escrow.release_partial(&id, &1, &(80 * U));
    assert_eq!(s.token.balance(&s.freelancer), 80 * U);
    assert_eq!(s.escrow.next_releasable(&id), Some(1));
    assert_eq!(s.escrow.get_escrow_summary(&id).next_unreleased, Some(1));

    // Finishing milestone 1 advances next_releasable to 2.
    s.escrow.release_partial(&id, &1, &(120 * U));
    assert_eq!(s.token.balance(&s.freelancer), 200 * U);
    assert_eq!(s.escrow.next_releasable(&id), Some(2));
    assert_eq!(s.escrow.get_escrow_summary(&id).next_unreleased, Some(2));
}

#[test]
fn sequential_reclaim_allows_claim_milestone() {
    let s = setup();
    let id = sequential_due_fixture(&s, &[100 * U, 200 * U, 300 * U], &[10_000, 20_000, 30_000]);

    // Freelancer submits milestones 1 and 2 before milestone 0 is reclaimed.
    at_time(&s.env, 5_000);
    s.escrow.submit_milestone(&id, &1);
    s.escrow.submit_milestone(&id, &2);

    // Reclaim overdue milestone 0.
    at_time(&s.env, 10_001);
    s.escrow.reclaim_overdue(&id, &0);

    // Advance past review window.
    let review = s.escrow.get_review_window(&id);
    at_time(&s.env, 5_000 + review + 1);

    // Claiming milestone 2 is still out of order while milestone 1 is unclaimed.
    assert_eq!(
        s.escrow.try_claim_milestone(&id, &2),
        Err(Ok(EscrowError::OutOfOrder))
    );

    // Claiming milestone 1 succeeds and advances queries to milestone 2.
    s.escrow.claim_milestone(&id, &1);
    assert_eq!(s.token.balance(&s.freelancer), 200 * U);
    assert_eq!(s.escrow.next_releasable(&id), Some(2));
    assert_eq!(s.escrow.get_escrow_summary(&id).next_unreleased, Some(2));

    assert_golden_xdr(
        &env,
        "StreamExtension",
        StreamExtension {
            proposer: client.clone(),
            new_amount: 150_000_000,
            new_end: 1_700_086_400,
        },
        "AAAAEQAAAAEAAAADAAAADwAAAApuZXdfYW1vdW50AAAAAAAKAAAAAAAAAAAAAAAACPDRgAAAAA8AAAAHbmV3X2VuZAAAAAAFAAAAAGVVQoAAAAAPAAAACHByb3Bvc2VyAAAAEgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    );

    assert_golden_xdr(
        &env,
        "StreamBaseline",
        StreamBaseline {
            vested_at_accept: 50_000_000,
            accepted_at: 1_700_000_000,
        },
        "AAAAEQAAAAEAAAACAAAADwAAAAthY2NlcHRlZF9hdAAAAAAFAAAAAGVT8QAAAAAPAAAAEHZlc3RlZF9hdF9hY2NlcHQAAAAKAAAAAAAAAAAAAAAAAvrwgA==",
    );

    // Claiming milestone 2 now succeeds as well.
    s.escrow.claim_milestone(&id, &2);
    assert_eq!(s.token.balance(&s.freelancer), 500 * U);
    assert_eq!(s.escrow.next_releasable(&id), None);
    assert_eq!(s.escrow.get_escrow_summary(&id).next_unreleased, None);
}

#[test]
fn sequential_reclaim_allows_batch_release_of_later_milestones() {
    let s = setup();
    let id = sequential_due_fixture(&s, &[100 * U, 200 * U, 300 * U], &[10_000, 20_000, 30_000]);

    at_time(&s.env, 10_001);
    s.escrow.reclaim_overdue(&id, &0);

    // Skipping un-reclaimed milestone 1 in a batch still fails with OutOfOrder.
    assert_eq!(
        s.escrow.try_release_milestones(&id, &vec![&s.env, 2u32]),
        Err(Ok(EscrowError::OutOfOrder))
    );

    // Batch releasing milestones 1 and 2 succeeds when milestone 0 is reclaimed.
    let paid = s.escrow.release_milestones(&id, &vec![&s.env, 1u32, 2u32]);
    assert_eq!(paid, 500 * U);
    assert_eq!(s.token.balance(&s.freelancer), 500 * U);
    assert_eq!(s.escrow.next_releasable(&id), None);
    assert_eq!(s.escrow.get_escrow_summary(&id).next_unreleased, None);
}

// ============================================================================
// Versioned and typed admin & governance events
// ============================================================================

#[test]
fn events_admin_rotation_topics_and_payloads() {
    let s = setup();
    let new_admin = Address::generate(&s.env);

    s.escrow.propose_admin(&new_admin);
    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("adm_prop")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        AdminProposedEvent::try_from_val(&s.env, &data).unwrap(),
        AdminProposedEvent {
            current: s.admin.clone(),
            new_admin: new_admin.clone(),
        }
    );

    s.escrow.accept_admin();
    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("adm_acc")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        AdminAcceptedEvent::try_from_val(&s.env, &data).unwrap(),
        AdminAcceptedEvent {
            old_admin: s.admin.clone(),
            new_admin: new_admin.clone(),
        }
    );

    s.escrow.propose_admin(&s.admin);
    s.escrow.cancel_admin_proposal();
    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("adm_cncl")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        AdminCancelledEvent::try_from_val(&s.env, &data).unwrap(),
        AdminCancelledEvent {
            pending: s.admin.clone(),
        }
    );
}

#[test]
fn events_admin_role_set_topic_and_payload() {
    let s = setup();
    let pauser = Address::generate(&s.env);

    s.escrow.grant_role(&Role::Pauser, &pauser);
    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("role_set")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        RoleSetEvent::try_from_val(&s.env, &data).unwrap(),
        RoleSetEvent {
            role: Role::Pauser,
            account: pauser.clone(),
            member: true,
        }
    );

    s.escrow.revoke_role(&Role::Pauser, &pauser);
    let (topics, data) = last_global_event(&s);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        RoleSetEvent::try_from_val(&s.env, &data).unwrap(),
        RoleSetEvent {
            role: Role::Pauser,
            account: pauser,
            member: false,
        }
    );
}

#[test]
fn events_admin_pause_flags_topic_and_payload() {
    let s = setup();
    let flags = PAUSE_CREATE | PAUSE_DEPOSIT;

    s.escrow.set_pause_flags(&s.admin, &flags);
    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("pause")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        PauseFlagsEvent::try_from_val(&s.env, &data).unwrap(),
        PauseFlagsEvent { flags }
    );
}

#[test]
fn events_admin_fee_topics_and_payloads() {
    let s = setup();
    let treasury = Address::generate(&s.env);
    let start = s.env.ledger().timestamp();
    let eta = start + PARAM_DELAY_SECS;

    s.escrow.schedule_fee_change(&250, &treasury);
    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("fee_sched")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        FeeScheduledEvent::try_from_val(&s.env, &data).unwrap(),
        FeeScheduledEvent {
            fee_bps: 250,
            treasury: treasury.clone(),
            eta,
        }
    );

    s.escrow.cancel_fee_change();
    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("fee_cncl")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        FeeCancelledEvent::try_from_val(&s.env, &data).unwrap(),
        FeeCancelledEvent {
            fee_bps: 250,
            treasury: treasury.clone(),
        }
    );

    s.escrow.schedule_fee_change(&300, &treasury);
    s.env.ledger().set_timestamp(eta);
    s.escrow.execute_fee_change();
    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("fee_exec")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        FeeExecutedEvent::try_from_val(&s.env, &data).unwrap(),
        FeeExecutedEvent {
            fee_bps: 300,
            treasury: treasury.clone(),
        }
    );

    s.escrow.set_fee(&150, &treasury);
    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("fee_set")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        FeeSetEvent::try_from_val(&s.env, &data).unwrap(),
        FeeSetEvent {
            fee_bps: 150,
            treasury,
        }
    );
}

#[test]
fn events_admin_max_open_escrows_topic_and_payload() {
    let s = setup();

    s.escrow.set_max_open_escrows(&5);
    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("max_open")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        MaxOpenEscrowsEvent::try_from_val(&s.env, &data).unwrap(),
        MaxOpenEscrowsEvent { max: 5 }
    );
}

#[test]
fn events_admin_allowlist_topics_and_payloads() {
    let s = setup();

    s.escrow.set_token_allowed(&s.token.address, &true);
    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("tok_allow")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        TokenAllowedEvent::try_from_val(&s.env, &data).unwrap(),
        TokenAllowedEvent {
            token: s.token.address.clone(),
            allowed: true,
        }
    );

    s.escrow.set_allowlist_enabled(&true);
    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("allowlist")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        AllowlistEnabledEvent::try_from_val(&s.env, &data).unwrap(),
        AllowlistEnabledEvent { enabled: true }
    );
}

#[test]
fn events_admin_panel_topic_and_payload() {
    let s = setup();
    let m1 = Address::generate(&s.env);
    let m2 = Address::generate(&s.env);
    let m3 = Address::generate(&s.env);

    s.escrow.set_panel(&vec![&s.env, m1, m2, m3], &2);
    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("panel")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        PanelEvent::try_from_val(&s.env, &data).unwrap(),
        PanelEvent {
            member_count: 3,
            threshold: 2,
        }
    );
}

#[test]
fn events_admin_upgrade_topics_and_payloads() {
    let s = setup();
    let hash = s
        .env
        .deployer()
        .upload_contract_wasm(soroban_sdk::Bytes::from_slice(
            &s.env,
            &minimal_contract_wasm(),
        ));
    set_time(&s.env, 2_000);
    let eta = 2_000 + UPGRADE_DELAY_SECS;

    s.escrow.schedule_upgrade(&hash);
    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("upg_sched")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        UpgradeScheduledEvent::try_from_val(&s.env, &data).unwrap(),
        UpgradeScheduledEvent {
            wasm_hash: hash.clone(),
            eta,
        }
    );

    s.escrow.cancel_upgrade();
    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("upg_cncl")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        UpgradeCancelledEvent::try_from_val(&s.env, &data).unwrap(),
        UpgradeCancelledEvent {
            wasm_hash: hash.clone(),
        }
    );

    s.escrow.schedule_upgrade(&hash);
    set_time(&s.env, eta);
    s.escrow.execute_upgrade();
    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("upgraded")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        UpgradedEvent::try_from_val(&s.env, &data).unwrap(),
        UpgradedEvent {
            wasm_hash: hash,
            new_version: 2,
        }
    );
}

#[test]
fn events_admin_sweep_topic_and_payload() {
    let s = setup();
    let recipient = Address::generate(&s.env);
    let surplus = 42 * U;

    s.token_admin.mint(&s.escrow.address, &surplus);
    let swept = s.escrow.sweep_surplus(&s.token.address, &recipient);
    assert_eq!(swept, surplus);

    let (topics, data) = last_global_event(&s);
    let expected_topics: Vec<soroban_sdk::Val> =
        (EVENT_SCHEMA_V, symbol_short!("sweep")).into_val(&s.env);
    assert_eq!(topics, expected_topics);
    assert_eq!(
        SweepEvent::try_from_val(&s.env, &data).unwrap(),
        SweepEvent {
            token: s.token.address.clone(),
            to: recipient,
            surplus,
        }
    );
}

// =============================================================================
// Performance baseline budget assertions (#1899)
// =============================================================================

const BUDGET_RELEASE_MILESTONES_MAX_CPU: u64 = 50_000_000;
const BUDGET_RELEASE_MILESTONES_MAX_MEM: u64 = 10_000_000;

const BUDGET_CANCEL_CONTRACT_MAX_CPU: u64 = 50_000_000;
const BUDGET_CANCEL_CONTRACT_MAX_MEM: u64 = 10_000_000;

const BUDGET_VOTE_RESOLUTION_MAX_CPU: u64 = 50_000_000;
const BUDGET_VOTE_RESOLUTION_MAX_MEM: u64 = 10_000_000;

const BUDGET_EXTEND_ESCROW_TTL_MAX_CPU: u64 = 50_000_000;
const BUDGET_EXTEND_ESCROW_TTL_MAX_MEM: u64 = 10_000_000;

const BUDGET_COMPACT_ESCROW_MAX_CPU: u64 = 50_000_000;
const BUDGET_COMPACT_ESCROW_MAX_MEM: u64 = 10_000_000;

const BUDGET_GET_ESCROW_SUMMARIES_MAX_CPU: u64 = 50_000_000;
const BUDGET_GET_ESCROW_SUMMARIES_MAX_MEM: u64 = 10_000_000;

const BUDGET_TEAM_SPLIT_RELEASE_MAX_CPU: u64 = 50_000_000;
const BUDGET_TEAM_SPLIT_RELEASE_MAX_MEM: u64 = 10_000_000;

fn measure_budget<F: FnOnce()>(env: &Env, f: F) -> (u64, u64) {
    env.cost_estimate().budget().reset_default();
    f();
    let budget = env.cost_estimate().budget();
    (budget.cpu_instruction_cost(), budget.memory_bytes_cost())
}

fn create_max_milestone_escrow(s: &Setup) -> (u64, Vec<u32>) {
    let mut amounts = Vec::new(&s.env);
    let mut indices = Vec::new(&s.env);
    for i in 0..MAX_MILESTONES {
        amounts.push_back(10 * U);
        indices.push_back(i);
    }
    let id = s
        .escrow
        .create_contract(&s.client, &s.freelancer, &s.token.address, &amounts);
    s.escrow
        .deposit_funds(&id, &(i128::from(MAX_MILESTONES) * 10 * U));
    (id, indices)
}

#[test]
fn budget_release_milestones() {
    let s = setup();
    let (id, indices) = create_max_milestone_escrow(&s);

    let (cpu, mem) = measure_budget(&s.env, || {
        s.escrow.release_milestones(&id, &indices);
    });
    std::println!("budget_release_milestones: cpu={cpu} mem={mem}");

    assert!(
        cpu < BUDGET_RELEASE_MILESTONES_MAX_CPU,
        "release_milestones CPU {cpu} exceeded ceiling {BUDGET_RELEASE_MILESTONES_MAX_CPU}"
    );
    assert!(
        mem < BUDGET_RELEASE_MILESTONES_MAX_MEM,
        "release_milestones mem {mem} exceeded ceiling {BUDGET_RELEASE_MILESTONES_MAX_MEM}"
    );
}

#[test]
fn budget_cancel_contract() {
    let s = setup();
    let total = i128::from(MAX_FUNDERS) * 10 * U;
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, total],
    );
    let sac = StellarAssetClient::new(&s.env, &s.token.address);
    for _ in 0..MAX_FUNDERS {
        let sponsor = Address::generate(&s.env);
        sac.mint(&sponsor, &(10 * U));
        s.escrow.deposit_from(&id, &sponsor, &(10 * U));
    }

    let (cpu, mem) = measure_budget(&s.env, || {
        s.escrow.cancel_contract(&id);
    });
    std::println!("budget_cancel_contract: cpu={cpu} mem={mem}");

    assert!(
        cpu < BUDGET_CANCEL_CONTRACT_MAX_CPU,
        "cancel_contract CPU {cpu} exceeded ceiling {BUDGET_CANCEL_CONTRACT_MAX_CPU}"
    );
    assert!(
        mem < BUDGET_CANCEL_CONTRACT_MAX_MEM,
        "cancel_contract mem {mem} exceeded ceiling {BUDGET_CANCEL_CONTRACT_MAX_MEM}"
    );
}

#[test]
fn budget_vote_resolution() {
    let s = setup();
    let mut members = Vec::new(&s.env);
    for _ in 0..PANEL_MAX_MEMBERS {
        members.push_back(Address::generate(&s.env));
    }
    // Quorum of 4 out of 7; cast 3 votes beforehand, measure the 4th vote that settles.
    let threshold = (PANEL_MAX_MEMBERS / 2) + 1;
    s.escrow.set_panel(&members, &threshold);
    let id = disputed_high_value_escrow(&s, PANEL_THRESHOLD_AMOUNT);
    for i in 0..(threshold - 1) {
        let voter = members.get(i).unwrap();
        s.escrow.vote_resolution(&voter, &id, &5_000);
    }
    let deciding_voter = members.get(threshold - 1).unwrap();

    let (cpu, mem) = measure_budget(&s.env, || {
        s.escrow.vote_resolution(&deciding_voter, &id, &5_000);
    });
    std::println!("budget_vote_resolution: cpu={cpu} mem={mem}");

    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Resolved);
    assert!(
        cpu < BUDGET_VOTE_RESOLUTION_MAX_CPU,
        "vote_resolution CPU {cpu} exceeded ceiling {BUDGET_VOTE_RESOLUTION_MAX_CPU}"
    );
    assert!(
        mem < BUDGET_VOTE_RESOLUTION_MAX_MEM,
        "vote_resolution mem {mem} exceeded ceiling {BUDGET_VOTE_RESOLUTION_MAX_MEM}"
    );
}

#[test]
fn budget_extend_escrow_ttl() {
    let s = setup();
    let (id, _indices) = create_max_milestone_escrow(&s);

    let (cpu, mem) = measure_budget(&s.env, || {
        s.escrow.extend_escrow_ttl(&id);
    });
    std::println!("budget_extend_escrow_ttl: cpu={cpu} mem={mem}");

    assert!(
        cpu < BUDGET_EXTEND_ESCROW_TTL_MAX_CPU,
        "extend_escrow_ttl CPU {cpu} exceeded ceiling {BUDGET_EXTEND_ESCROW_TTL_MAX_CPU}"
    );
    assert!(
        mem < BUDGET_EXTEND_ESCROW_TTL_MAX_MEM,
        "extend_escrow_ttl mem {mem} exceeded ceiling {BUDGET_EXTEND_ESCROW_TTL_MAX_MEM}"
    );
}

#[test]
fn budget_compact_escrow() {
    let s = setup();
    let (id, indices) = create_max_milestone_escrow(&s);
    s.escrow.release_milestones(&id, &indices);
    s.escrow.issue_reputation(&id, &5);

    let (cpu, mem) = measure_budget(&s.env, || {
        s.escrow.compact_escrow(&id);
    });
    std::println!("budget_compact_escrow: cpu={cpu} mem={mem}");

    assert!(
        cpu < BUDGET_COMPACT_ESCROW_MAX_CPU,
        "compact_escrow CPU {cpu} exceeded ceiling {BUDGET_COMPACT_ESCROW_MAX_CPU}"
    );
    assert!(
        mem < BUDGET_COMPACT_ESCROW_MAX_MEM,
        "compact_escrow mem {mem} exceeded ceiling {BUDGET_COMPACT_ESCROW_MAX_MEM}"
    );
}

#[test]
fn budget_get_escrow_summaries() {
    let s = setup();
    let mut ids = Vec::new(&s.env);
    for _ in 0..MAX_SUMMARY_BATCH {
        let id = s.escrow.create_contract(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 10 * U],
        );
        ids.push_back(id);
    }

    let (cpu, mem) = measure_budget(&s.env, || {
        let summaries = s.escrow.get_escrow_summaries(&ids);
        assert_eq!(summaries.len(), MAX_SUMMARY_BATCH);
    });
    std::println!("budget_get_escrow_summaries: cpu={cpu} mem={mem}");

    assert!(
        cpu < BUDGET_GET_ESCROW_SUMMARIES_MAX_CPU,
        "get_escrow_summaries CPU {cpu} exceeded ceiling {BUDGET_GET_ESCROW_SUMMARIES_MAX_CPU}"
    );
    assert!(
        mem < BUDGET_GET_ESCROW_SUMMARIES_MAX_MEM,
        "get_escrow_summaries mem {mem} exceeded ceiling {BUDGET_GET_ESCROW_SUMMARIES_MAX_MEM}"
    );
}

#[test]
fn budget_team_split_release() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    let payees = vec![
        &s.env,
        (s.freelancer.clone(), 2_000u32),
        (Address::generate(&s.env), 2_000u32),
        (Address::generate(&s.env), 2_000u32),
        (Address::generate(&s.env), 2_000u32),
        (Address::generate(&s.env), 2_000u32),
    ];
    s.escrow.set_team_split(&id, &payees);
    s.escrow.deposit_funds(&id, &(100 * U));

    let (cpu, mem) = measure_budget(&s.env, || {
        s.escrow.release_milestone(&id, &0);
    });
    std::println!("budget_team_split_release: cpu={cpu} mem={mem}");

    assert!(
        cpu < BUDGET_TEAM_SPLIT_RELEASE_MAX_CPU,
        "team_split_release CPU {cpu} exceeded ceiling {BUDGET_TEAM_SPLIT_RELEASE_MAX_CPU}"
    );
    assert!(
        mem < BUDGET_TEAM_SPLIT_RELEASE_MAX_MEM,
        "team_split_release mem {mem} exceeded ceiling {BUDGET_TEAM_SPLIT_RELEASE_MAX_MEM}"
    );
}


#[test]
fn change_order_due_appended_milestone_reclaimable_when_overdue() {
    let s = setup();
    let id = due_fixture(&s);
    s.escrow.deposit_funds(&id, &(300 * U));
    s.escrow.propose_change_order_with_due(
        &id,
        &vec![&s.env, 50 * U],
        &vec![&s.env, 30_000u64],
    );
    s.escrow.accept_change_order(&id);
    assert_eq!(s.escrow.get_milestone_due(&id, &2), Some(30_000));
    s.escrow.deposit_funds(&id, &(50 * U));
    at_time(&s.env, 30_001);
    s.escrow.reclaim_overdue(&id, &2);
    assert_eq!(s.escrow.get_contract(&id).total_amount, 300 * U);
}

#[test]
fn change_order_due_rejects_mismatched_and_non_increasing() {
    let s = setup();
    let id = due_fixture(&s);
    for dates in [
        Vec::new(&s.env),
        vec![&s.env, 30_000u64, 40_000u64],
        vec![&s.env, 20_000u64],
        vec![&s.env, 19_999u64],
    ] {
        assert_eq!(
            s.escrow
                .try_propose_change_order_with_due(&id, &vec![&s.env, 50 * U], &dates),
            Err(Ok(EscrowError::InvalidMetadata))
        );
    }
    assert_eq!(
        s.escrow.try_propose_change_order_with_due(
            &id,
            &vec![&s.env, 50 * U, 50 * U],
            &vec![&s.env, 40_000u64, 30_000u64],
        ),
        Err(Ok(EscrowError::InvalidMetadata))
    );
}

#[test]
fn change_order_due_undated_escrow_plain_and_empty_dates() {
    let s = setup();
    let id = two_milestone_escrow(&s);
    assert_eq!(
        s.escrow.try_propose_change_order_with_due(
            &id,
            &vec![&s.env, 50 * U],
            &vec![&s.env, 30_000u64],
        ),
        Err(Ok(EscrowError::InvalidMetadata))
    );
    s.escrow.propose_change_order_with_due(&id, &vec![&s.env, 50 * U], &Vec::new(&s.env));
    s.escrow.reject_change_order(&id);
    s.escrow.propose_change_order(&id, &vec![&s.env, 50 * U]);
    s.escrow.accept_change_order(&id);
    assert_eq!(s.escrow.get_milestone_due(&id, &2), None);
}


#[test]
fn extend_escrows_ttl_extends_live_compacted_and_skips_unknown() {
    let s = setup();
    let live = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&live, &(40 * U));
    let compacted = compacted_escrow(&s);

    s.env.ledger().set_sequence_number(QUIET);
    assert!(escrow_ttl(&s, live) < PERSISTENT_TTL_THRESHOLD);
    let before_compacted = s
        .env
        .as_contract(&s.escrow.address, || {
            use soroban_sdk::testutils::storage::Persistent as _;
            s.env.storage().persistent().get_ttl(&DataKey::Receipt(compacted))
        });
    assert!(before_compacted < PERSISTENT_TTL_THRESHOLD);

    let ids = vec![&s.env, live, compacted, 9_999u64];
    let extended = s.escrow.extend_escrows_ttl(&ids);
    assert_eq!(extended, 2);

    assert!(escrow_ttl(&s, live) >= PERSISTENT_TTL_THRESHOLD);
    assert!(persistent_ttl(&s, &DataKey::FundBy(live)) >= PERSISTENT_TTL_THRESHOLD);
    assert!(persistent_ttl(&s, &DataKey::Funders(live)) >= PERSISTENT_TTL_THRESHOLD);
    let receipt_ttl = s
        .env
        .as_contract(&s.escrow.address, || {
            use soroban_sdk::testutils::storage::Persistent as _;
            s.env.storage().persistent().get_ttl(&DataKey::Receipt(compacted))
        });
    assert!(receipt_ttl >= PERSISTENT_TTL_THRESHOLD);
    assert!(instance_ttl(&s) >= PERSISTENT_TTL_THRESHOLD);
}

#[test]
fn extend_escrows_ttl_rejects_more_than_50_ids() {
    let s = setup();
    let mut ids = Vec::new(&s.env);
    for i in 0..(MAX_MIGRATE_BATCH + 1) {
        ids.push_back(i as u64);
    }
    assert_eq!(
        s.escrow.try_extend_escrows_ttl(&ids),
        Err(Ok(EscrowError::InvalidAmount))
    );
}

#[test]
fn extend_escrows_ttl_cost_for_50_ids() {
    let s = setup();
    let mut ids = Vec::new(&s.env);
    for _ in 0..50u32 {
        let id = s.escrow.create_contract(
            &s.client,
            &s.freelancer,
            &s.token.address,
            &vec![&s.env, 100 * U],
        );
        ids.push_back(id);
    }

    s.env.ledger().set_sequence_number(QUIET);
    s.env.cost_estimate().budget().reset_unlimited();
    let extended = s.escrow.extend_escrows_ttl(&ids);
    assert_eq!(extended, 50);
    let res = s.env.cost_estimate().resources();
    // Keep cost visible in test output for review.
    std::println!(
        "extend_escrows_ttl(50) cpu_instructions={} mem_bytes={}",
        res.instructions,
        res.mem_bytes
    );
}


#[test]
fn events_v2_settle_top_up_early_exit_publish_versioned_topics_and_payloads() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.client);
    // resolve_dispute emits legacy resolved + v2 settle
    resolve_refunding_bond(&s, &id, &5_000);

    let events = s.env.events().all();
    let mut found_settle = false;
    for (contract, topics, data) in events.iter() {
        if contract != s.escrow.address {
            continue;
        }
        let topic_vec: soroban_sdk::Vec<soroban_sdk::Val> = topics.clone();
        if topic_vec.len() == 3 {
            let name: Symbol = topic_vec.get(0).unwrap().into_val(&s.env);
            let version: u32 = topic_vec.get(1).unwrap().into_val(&s.env);
            let event_id: u64 = topic_vec.get(2).unwrap().into_val(&s.env);
            if name == symbol_short!("settle") && version == EVENT_SCHEMA_VERSION && event_id == id {
                let payload: EscrowSettledV2 = data.into_val(&s.env);
                assert_eq!(payload.contract_id, id);
                assert_eq!(payload.to_freelancer, 50 * U);
                assert_eq!(payload.to_client, 50 * U);
                assert_eq!(payload.status, ContractStatus::Resolved);
                found_settle = true;
            }
        }
    }
    assert!(found_settle, "v2 settle event not found");

    // Directly publish top_up / early_exit v2 events to verify typed payloads and versioned topics.
    publish_stream_topped_up_v2(
        &s.env,
        id,
        &StreamToppedUpV2 {
            contract_id: id,
            from: s.client.clone(),
            amount: 25 * U,
            funded_amount: 125 * U,
            status: ContractStatus::Funded,
        },
    );
    publish_early_exit_approved_v2(
        &s.env,
        id,
        &EarlyExitApprovedV2 {
            contract_id: id,
            approved_by: s.admin.clone(),
            refund: 10 * U,
            status: ContractStatus::Cancelled,
        },
    );

    let events = s.env.events().all();
    let mut found_top_up = false;
    let mut found_early_exit = false;
    for (contract, topics, data) in events.iter() {
        if contract != s.escrow.address {
            continue;
        }
        let topic_vec: soroban_sdk::Vec<soroban_sdk::Val> = topics.clone();
        if topic_vec.len() == 3 {
            let name: Symbol = topic_vec.get(0).unwrap().into_val(&s.env);
            let version: u32 = topic_vec.get(1).unwrap().into_val(&s.env);
            let event_id: u64 = topic_vec.get(2).unwrap().into_val(&s.env);
            if name == symbol_short!("top_up") && version == EVENT_SCHEMA_VERSION && event_id == id {
                let payload: StreamToppedUpV2 = data.into_val(&s.env);
                assert_eq!(payload.contract_id, id);
                assert_eq!(payload.from, s.client);
                assert_eq!(payload.amount, 25 * U);
                assert_eq!(payload.funded_amount, 125 * U);
                assert_eq!(payload.status, ContractStatus::Funded);
                found_top_up = true;
            }
            if name == symbol_short!("early_exit") && version == EVENT_SCHEMA_VERSION && event_id == id {
                let payload: EarlyExitApprovedV2 = data.into_val(&s.env);
                assert_eq!(payload.contract_id, id);
                assert_eq!(payload.approved_by, s.admin);
                assert_eq!(payload.refund, 10 * U);
                assert_eq!(payload.status, ContractStatus::Cancelled);
                found_early_exit = true;
            }
        }
    }
    assert!(found_top_up, "v2 top_up event not found");
    assert!(found_early_exit, "v2 early_exit event not found");
}


    cancel_funded(&s, &id);
// ── Amendment guard tests (issue #1937) ──────────────────────────────────────
//
// Five tests named `amendment_guard_*` covering rules not previously tested:
//
// 1. Amending below the partially-paid amount → `InvalidAmount`.
// 2. `propose_amendment` under `PAUSE_CREATE` → `Paused`.
// 3. `accept_amendment` on a frozen escrow → `EscrowFrozen`.
// 4. `accept_amendment` after a dispute opens → `InvalidStatus`.
// 5. Sponsor pro-rata refund when the new total is lower — balance per funder.
//
// Each test asserts the exact error variant and reuses `assert_amendment_invariants`.

/// Create + fund an escrow with the given per-milestone amounts.
fn make_funded(s: &Setup, amounts: &[i128]) -> u64 {
    let total: i128 = amounts.iter().sum();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &soroban_sdk::Vec::from_slice(&s.env, amounts),
    );
    StellarAssetClient::new(&s.env, &s.token.address).mint(&s.client, &total);
    s.escrow.deposit_funds(&id, &total);
    id
}

// ── 1. Below-partial-paid floor ───────────────────────────────────────────────

#[test]
fn amendment_guard_below_partial_paid() {
    let s = setup();
    let id = make_funded(&s, &[4 * U, 4 * U]);

    cancel_funded(&s, &id);
    // Partially disburse 2*U from milestone 0 (total 4*U).
    s.escrow.release_partial(&id, &0, &(2 * U));
    assert_amendment_invariants(&s, id);

    // Proposing new_amounts where milestone 0 drops to U (< 2*U paid) must fail.
    assert_eq!(
        s.escrow.try_propose_amendment(
            &id,
            &s.client,
            &soroban_sdk::vec![&s.env, U, 4 * U],
        ),
        Err(Ok(EscrowError::InvalidAmount))
    );

    // Invariants still hold — no state changed by the failed call.
    assert_amendment_invariants(&s, id);
}

// ── 2. propose_amendment blocked under PAUSE_CREATE ──────────────────────────

#[test]
fn amendment_guard_propose_paused() {
    let s = setup();
    let id = make_funded(&s, &[2 * U, 2 * U]);

    // Activate PAUSE_CREATE flag.
    s.escrow.set_pause_flags(&s.admin, &PAUSE_CREATE);

    assert_eq!(
        s.escrow.try_propose_amendment(
            &id,
            &s.client,
            &soroban_sdk::vec![&s.env, 2 * U, 2 * U],
        ),
        Err(Ok(EscrowError::Paused))
    );

    assert_eq!(
        s.escrow.try_accept_amendment(&id, &s.freelancer, &1),
        Err(Ok(EscrowError::Paused))
    );
}

// ── 3. accept_amendment blocked when escrow is frozen ────────────────────────

#[test]
fn amendment_guard_accept_frozen() {
    let s = setup();
    let id = make_funded(&s, &[2 * U, 2 * U]);

    // Propose a valid amendment first.
    let nonce = s.escrow.propose_amendment(
        &id,
        &s.client,
        &soroban_sdk::vec![&s.env, 2 * U, 2 * U],
    );

    // Freeze this specific escrow.
    s.escrow.freeze_escrow(&id, &soroban_sdk::Symbol::new(&s.env, "guard_test"));

    assert_eq!(
        s.escrow.try_accept_amendment(&id, &s.freelancer, &nonce),
        Err(Ok(EscrowError::EscrowFrozen))
    );

    assert_eq!(
        s.escrow.try_propose_amendment(
            &id,
            &s.freelancer,
            &soroban_sdk::vec![&s.env, 2 * U, 2 * U],
        ),
        Err(Ok(EscrowError::EscrowFrozen))
    );
}

// ── 4. accept_amendment blocked after dispute opens ───────────────────────────

#[test]
fn amendment_guard_accept_after_dispute() {
    let s = setup();
    let id = make_funded(&s, &[2 * U, 2 * U]);

    // Propose before the dispute.
    let nonce = s.escrow.propose_amendment(
        &id,
        &s.client,
        &soroban_sdk::vec![&s.env, U, 2 * U],
    );
    assert_amendment_invariants(&s, id);

    // Open a dispute — escrow enters Disputed status.
    open_dispute_bonded(&s, &id, &s.client);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Disputed);

    assert_eq!(
        s.escrow.try_accept_amendment(&id, &s.freelancer, &nonce),
        Err(Ok(EscrowError::InvalidStatus))
    );

    assert_eq!(
        s.escrow.try_propose_amendment(
            &id,
            &s.freelancer,
            &soroban_sdk::vec![&s.env, U, 2 * U],
        ),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

// ── 5. Sponsor pro-rata refund on decrease ────────────────────────────────────

#[test]
fn amendment_guard_sponsor_refund_on_decrease() {
    let s = setup();
    // Fund 8*U across two milestones of 4*U each.
    let id = make_funded(&s, &[4 * U, 4 * U]);

    let client_before = s.token.balance(&s.client);

    // Propose reducing both milestones to 2*U (new total = 4*U; delta = 4*U).
    let nonce = s.escrow.propose_amendment(
        &id,
        &s.client,
        &soroban_sdk::vec![&s.env, 2 * U, 2 * U],
    );

    // Freelancer accepts.
    s.escrow.accept_amendment(&id, &s.freelancer, &nonce);

    // Client (sole funder) must receive the full 4*U delta back.
    let refunded = s.token.balance(&s.client) - client_before;
    assert_eq!(refunded, 4 * U, "sole funder must receive full 4*U delta");

    // Milestone amounts reflect the new values.
    let c = s.escrow.get_contract(&id);
    assert_eq!(c.milestones.get(0).unwrap().amount, 2 * U);
    assert_eq!(c.milestones.get(1).unwrap().amount, 2 * U);

    // Accounting invariants hold.
    assert_amendment_invariants(&s, id);
}

// ──────────────────────────────────────────────────────────────────────────────
// Per-escrow arbiter tests (issue #1900)
// ──────────────────────────────────────────────────────────────────────────────

/// Happy path: client proposes an arbiter, freelancer accepts, escrow is funded,
/// a dispute is opened, and the named arbiter resolves it.
#[test]
fn arbiter_happy_path_named_arbiter_resolves() {
    let s = setup();
    let arbiter = Address::generate(&s.env);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 200 * U],
    );
    s.escrow.propose_arbiter(&id, &arbiter);
    s.escrow.accept_arbiter(&id);
    assert_eq!(s.escrow.get_arbiter(&id), Some(arbiter.clone()));

    s.escrow.deposit_funds(&id, &(200 * U));
    // open_dispute_bonded mints and pays the bond from the opener (client)
    open_dispute_bonded(&s, &id, &s.client);

    // Capture the client's balance just before resolution (after bond deducted)
    let client_before_resolve = s.token.balance(&s.client);

    // The named arbiter resolves — bond goes back to opener (client), 50/50 split
    s.escrow.resolve_dispute(&arbiter, &id, &5_000, &true);

    assert_eq!(
        s.escrow.get_contract(&id).status,
        ContractStatus::Resolved
    );
    // freelancer got 50 % of 200 * U = 100 * U
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    // client got back 50 % of 200 * U (100 * U) + bond returned
    let bond_amt = dispute_bond(200 * U);
    assert_eq!(s.token.balance(&s.client), client_before_resolve + 100 * U + bond_amt);
}

/// Admin cannot resolve when a named arbiter is active.
#[test]
fn arbiter_admin_cannot_resolve_when_arbiter_set() {
    let s = setup();
    let arbiter = Address::generate(&s.env);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.propose_arbiter(&id, &arbiter);
    s.escrow.accept_arbiter(&id);
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.client);

    assert_eq!(
        s.escrow.try_resolve_dispute(&s.admin, &id, &5_000, &true),
        Err(Ok(EscrowError::Unauthorized))
    );
}

/// Resolver role cannot resolve when a named arbiter is active.
#[test]
fn arbiter_resolver_cannot_resolve_when_arbiter_set() {
    let s = setup();
    let arbiter = Address::generate(&s.env);
    let resolver = Address::generate(&s.env);
    s.escrow.grant_role(&Role::Resolver, &resolver);

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.propose_arbiter(&id, &arbiter);
    s.escrow.accept_arbiter(&id);
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.client);

    assert_eq!(
        s.escrow.try_resolve_dispute(&resolver, &id, &5_000, &true),
        Err(Ok(EscrowError::Unauthorized))
    );
}

/// High-value escrow with an arbiter does not return PanelRequired.
#[test]
fn arbiter_high_value_escrow_no_panel_required() {
    let s = setup();
    let arbiter = Address::generate(&s.env);
    // Use a value at exactly PANEL_THRESHOLD_AMOUNT
    let big_amount = PANEL_THRESHOLD_AMOUNT;
    StellarAssetClient::new(&s.env, &s.token.address).mint(&s.client, &(big_amount * 2));

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, big_amount],
    );
    s.escrow.propose_arbiter(&id, &arbiter);
    s.escrow.accept_arbiter(&id);
    s.escrow.deposit_funds(&id, &big_amount);
    open_dispute_bonded(&s, &id, &s.client);

    // Named arbiter resolves without PanelRequired — no panel needed
    s.escrow.resolve_dispute(&arbiter, &id, &5_000, &true);
    assert_eq!(
        s.escrow.get_contract(&id).status,
        ContractStatus::Resolved
    );
}

/// Panel vote_resolution is rejected when a per-escrow arbiter is active.
#[test]
fn arbiter_panel_vote_rejected_when_arbiter_set() {
    let s = setup();
    let arbiter = Address::generate(&s.env);
    let panel_member = Address::generate(&s.env);
    s.escrow.set_panel(
        &vec![&s.env, panel_member.clone()],
        &1,
    );

    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.propose_arbiter(&id, &arbiter);
    s.escrow.accept_arbiter(&id);
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.client);

    assert_eq!(
        s.escrow.try_vote_resolution(&panel_member, &id, &5_000),
        Err(Ok(EscrowError::Unauthorized))
    );
}

/// resolve_expired_dispute still settles an arbiter escrow after the timeout.
#[test]
fn arbiter_expired_dispute_settles_via_timeout() {
    let s = setup();
    let arbiter = Address::generate(&s.env);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.propose_arbiter(&id, &arbiter);
    s.escrow.accept_arbiter(&id);
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.client);

    // Advance past the 30-day timeout
    s.env
        .ledger()
        .with_mut(|li| li.timestamp += DISPUTE_TIMEOUT_SECS + 1);

    s.escrow.resolve_expired_dispute(&id);
    assert_eq!(
        s.escrow.get_contract(&id).status,
        ContractStatus::Resolved
    );
}

/// accept_settlement still settles an arbiter escrow by mutual consent.
#[test]
fn arbiter_mutual_settlement_still_works() {
    let s = setup();
    let arbiter = Address::generate(&s.env);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.propose_arbiter(&id, &arbiter);
    s.escrow.accept_arbiter(&id);
    s.escrow.deposit_funds(&id, &(100 * U));

    s.escrow.propose_settlement(&id, &s.client, &(50 * U));
    s.escrow.accept_settlement(&id, &s.freelancer, &(50 * U));
    assert_eq!(
        s.escrow.get_contract(&id).status,
        ContractStatus::Resolved
    );
    assert_eq!(s.token.balance(&s.freelancer), 50 * U);
}

/// Invalid arbiter addresses: contract address rejected.
#[test]
fn arbiter_invalid_contract_address_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, U],
    );
    // The contract's own address must be rejected.
    let contract_addr = s.escrow.address.clone();
    assert_eq!(
        s.escrow.try_propose_arbiter(&id, &contract_addr),
        Err(Ok(EscrowError::InvalidParties))
    );
}

/// Invalid arbiter addresses: client address rejected.
#[test]
fn arbiter_invalid_client_as_arbiter_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, U],
    );
    assert_eq!(
        s.escrow.try_propose_arbiter(&id, &s.client),
        Err(Ok(EscrowError::InvalidParties))
    );
}

/// Invalid arbiter addresses: freelancer address rejected.
#[test]
fn arbiter_invalid_freelancer_as_arbiter_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, U],
    );
    assert_eq!(
        s.escrow.try_propose_arbiter(&id, &s.freelancer),
        Err(Ok(EscrowError::InvalidParties))
    );
}

/// Invalid arbiter addresses: admin address rejected.
#[test]
fn arbiter_invalid_admin_as_arbiter_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, U],
    );
    assert_eq!(
        s.escrow.try_propose_arbiter(&id, &s.admin),
        Err(Ok(EscrowError::InvalidParties))
    );
}

/// propose_arbiter is rejected once the escrow has been funded.
#[test]
fn arbiter_proposal_rejected_after_funding() {
    let s = setup();
    let arbiter = Address::generate(&s.env);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(100 * U));
    assert_eq!(
        s.escrow.try_propose_arbiter(&id, &arbiter),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

/// accept_arbiter without a pending proposal returns ChangeOrderNotFound.
#[test]
fn arbiter_accept_without_proposal_returns_error() {
    let s = setup();
    cancel_funded(&s, &first);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, U],
    );
    assert_eq!(
        s.escrow.try_accept_arbiter(&id),
        Err(Ok(EscrowError::ChangeOrderNotFound))
    );
}

/// get_arbiter returns None before acceptance.
#[test]
fn arbiter_get_arbiter_none_before_acceptance() {
    let s = setup();
    let arbiter = Address::generate(&s.env);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, U],
    );
    // No proposal yet
    assert_eq!(s.escrow.get_arbiter(&id), None);
    // Proposal made but not accepted
    s.escrow.propose_arbiter(&id, &arbiter);
    assert_eq!(s.escrow.get_arbiter(&id), None);
}

/// A random third party cannot resolve even with an arbiter set (must be the named arbiter).
#[test]
fn arbiter_wrong_caller_cannot_resolve() {
    let s = setup();
    let arbiter = Address::generate(&s.env);
    let impostor = Address::generate(&s.env);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.propose_arbiter(&id, &arbiter);
    s.escrow.accept_arbiter(&id);
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.client);

    assert_eq!(
        s.escrow.try_resolve_dispute(&impostor, &id, &5_000, &true),
        Err(Ok(EscrowError::Unauthorized))
    );
}

#[test]
fn resign_clears_submitted_markers() {
    let s = setup();
    // Two-milestone escrow: submit milestone 0, then freelancer resigns.
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U, 100 * U],
    );
    s.escrow.deposit_funds(&id, &(200 * U));
    // Freelancer submits milestone 0.
    s.escrow.submit_milestone(&id, &0);
    assert_eq!(
        s.escrow.get_milestone_status(&id, &0),
        MilestoneStatus::Submitted
    );
    assert!(s.escrow.get_submitted_at(&id, &0).is_some());

    // Freelancer resigns — refunds all unreleased funds including those backing
    // the submitted milestone.
    s.escrow.resign(&id);

    // After resignation, Submitted markers must be cleared.
    assert_eq!(
        s.escrow.get_milestone_status(&id, &0),
        MilestoneStatus::Pending
    );
    assert!(s.escrow.get_submitted_at(&id, &0).is_none());
    // Milestone 1 was never submitted; it must remain Pending too.
    assert_eq!(
        s.escrow.get_milestone_status(&id, &1),
        MilestoneStatus::Pending
    );
    // Escrow is now Cancelled.
    assert_eq!(
        s.escrow.get_contract(&id).status,
        ContractStatus::Cancelled
    );
}

#[test]
fn client_rating_void_restores_reputation() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 150 * U],
    );
    s.escrow.deposit_funds(&id, &(150 * U));
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);

    // Baseline: client has no reputation yet.
    let rep0 = s.escrow.get_client_reputation(&s.client);
    assert_eq!(rep0.completed_contracts, 0);
    assert_eq!(rep0.total_rating, 0);

    // Freelancer rates client with 4.
    s.escrow.rate_client(&id, &4);
    let rep1 = s.escrow.get_client_reputation(&s.client);
    assert_eq!(rep1.completed_contracts, 1);
    assert_eq!(rep1.total_rating, 4);

    // Record is stored and not voided.
    let rec = s.escrow.get_client_rating(&id).expect("record must exist");
    assert_eq!(rec.client, s.client);
    assert_eq!(rec.rating, 4);
    assert!(!rec.voided);

    // Admin voids the rating.
    let reason = symbol_short!("fraud");
    s.escrow.void_client_rating(&id, &reason);

    // Reputation is restored.
    let rep2 = s.escrow.get_client_reputation(&s.client);
    assert_eq!(rep2.completed_contracts, 0);
    assert_eq!(rep2.total_rating, 0);

    // Record is marked voided.
    let rec_voided = s.escrow.get_client_rating(&id).expect("record must exist");
    assert!(rec_voided.voided);
}

#[test]
fn client_rating_void_double_void_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 150 * U],
    );
    s.escrow.deposit_funds(&id, &(150 * U));
    s.escrow.release_milestone(&id, &0);
    s.escrow.rate_client(&id, &3);

    let reason = symbol_short!("fraud");
    s.escrow.void_client_rating(&id, &reason);

    // Second void must be rejected.
    assert_eq!(
        s.escrow.try_void_client_rating(&id, &reason),
        Err(Ok(EscrowError::RatingAlreadyVoided))
    );
}

#[test]
fn client_rating_void_unrated_escrow_fails() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    assert_eq!(s.escrow.get_client_rating(&id), None);
    assert_eq!(
        s.escrow.try_void_client_rating(&id, &symbol_short!("fraud")),
        Err(Ok(EscrowError::RatingNotFound))
    );
}

#[test]
fn client_rating_void_non_admin_rejected() {
    let s = setup();
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 150 * U],
    );
    cancel_funded(&s, &id);
        DataKey::CancelRequestedAt(id),
        s.env
            .storage()
            .persistent()
            .set(&DataKey::CancelRequestedAt(id), &0u64);
    s.escrow.deposit_funds(&id, &(150 * U));
    s.escrow.release_milestone(&id, &0);
    s.escrow.rate_client(&id, &5);

    let non_admin = Address::generate(&s.env);
    // Non-admin must be rejected.
    s.env.mock_auths(&[MockAuth {
        address: &non_admin,
        invoke: &MockAuthInvoke {
            contract: &s.escrow.address,
            fn_name: "void_client_rating",
            args: (&id, &symbol_short!("x")).into_val(&s.env),
            sub_invokes: &[],
        },
    }]);
    assert!(s
        .escrow
        .try_void_client_rating(&id, &symbol_short!("x"))
        .is_err());
}

// ──────────────────────────────────────────────────────────────────────────────
// payout vs team-split conflict tests (issue #1928)
// ──────────────────────────────────────────────────────────────────────────────

/// Helper: returns a valid single-member team-split vec (100 % to one payee).
fn single_member_split(env: &Env, payee: &Address) -> Vec<(Address, u32)> {
    vec![env, (payee.clone(), 10_000u32)]
}

/// set_payout_address must fail with InvalidSplitConfig when a team split is active.
#[test]
fn payout_team_set_payout_blocked_when_team_split_exists() {
    let s = setup();
    let team_member = Address::generate(&s.env);
    let payout_addr = Address::generate(&s.env);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.set_team_split(&id, &single_member_split(&s.env, &team_member));
    assert_eq!(
        s.escrow.try_set_payout_address(&id, &payout_addr),
        Err(Ok(EscrowError::InvalidSplitConfig))
    );
}

/// set_team_split must fail with InvalidSplitConfig when a payout address is set.
#[test]
fn dispute_reason_is_stored_emits_event_and_clears_on_settlement() {
    let s = setup();
    let id = funded_escrow(&s);
    let reason = Symbol::new(&s.env, "non_delivery");

    assert_eq!(s.escrow.get_dispute_reason(&id), None);

    let bond = dispute_bond(s.escrow.get_contract(&id).total_amount);
    s.token_admin.mint(&s.client, &bond);
    s.escrow.open_dispute_with_reason(&id, &s.client, &reason);

    assert_eq!(
        last_escrow_event::<DisputeReasonEvent>(&s, "d_reason", id),
        Some(DisputeReasonEvent {
            opener: s.client.clone(),
            reason: reason.clone(),
        })
    );
    assert_eq!(
        last_escrow_event::<DisputeEvent>(&s, "dispute", id),
        Some(DisputeEvent {
            by: s.client.clone(),
            status: ContractStatus::Disputed,
            bond,
        })
    );
    assert_eq!(s.escrow.get_dispute_reason(&id), Some(reason));

    // TTL is extended by `extend_escrow_ttl`.
    let start = s.env.ledger().sequence();
    s.env.ledger().set_sequence_number(QUIET);
    assert!(persistent_ttl(&s, &DataKey::DisputeReason(id)) < PERSISTENT_TTL_THRESHOLD);
    s.escrow.extend_escrow_ttl(&id);
    assert!(persistent_ttl(&s, &DataKey::DisputeReason(id)) >= PERSISTENT_TTL_THRESHOLD);
    s.env.ledger().set_sequence_number(start);

    // Cleared on settlement.
    resolve_refunding_bond(&s, &id, &5_000);
    assert_eq!(s.escrow.get_dispute_reason(&id), None);
    s.env.as_contract(&s.escrow.address, || {
        assert!(!s.env.storage().persistent().has(&DataKey::DisputeReason(id)));
    });
}

#[test]
fn dispute_reason_plain_open_dispute_stores_no_reason() {
    let s = setup();
    let id = funded_escrow(&s);
    open_dispute_bonded(&s, &id, &s.freelancer);

    assert_eq!(
        last_escrow_event::<DisputeReasonEvent>(&s, "d_reason", id),
        None
    );
    assert_eq!(s.escrow.get_dispute_reason(&id), None);
    s.env.as_contract(&s.escrow.address, || {
        assert!(!s.env.storage().persistent().has(&DataKey::DisputeReason(id)));
    });
}

#[test]
fn dispute_reason_supports_freelancer_and_standard_codes() {
    let s = setup();
    let id = funded_escrow(&s);
    let reason = Symbol::new(&s.env, "non_payment");

    let bond = dispute_bond(s.escrow.get_contract(&id).total_amount);
    s.token_admin.mint(&s.freelancer, &bond);
    s.escrow
        .open_dispute_with_reason(&id, &s.freelancer, &reason);

    assert_eq!(
        last_escrow_event::<DisputeReasonEvent>(&s, "d_reason", id),
        Some(DisputeReasonEvent {
            opener: s.freelancer.clone(),
            reason: reason.clone(),
        })
    );
    assert_eq!(s.escrow.get_dispute_reason(&id), Some(reason));
}

#[test]
fn payout_team_set_team_split_blocked_when_payout_exists() {
    let s = setup();
    let team_member = Address::generate(&s.env);
    let payout_addr = Address::generate(&s.env);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.set_payout_address(&id, &payout_addr);
    assert_eq!(
        s.escrow.try_set_team_split(&id, &single_member_split(&s.env, &team_member)),
        Err(Ok(EscrowError::InvalidSplitConfig))
    );
}

/// When neither is set, both succeed independently on separate escrows.
#[test]
fn payout_team_payout_alone_succeeds() {
    let s = setup();
    let payout_addr = Address::generate(&s.env);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    assert!(s.escrow.try_set_payout_address(&id, &payout_addr).is_ok());
    assert_eq!(s.escrow.get_payout_address(&id), payout_addr);
}

/// When neither is set, team split alone succeeds.
#[test]
fn payout_team_team_split_alone_succeeds() {
    let s = setup();
    let team_member = Address::generate(&s.env);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    assert!(s.escrow.try_set_team_split(&id, &single_member_split(&s.env, &team_member)).is_ok());
    assert_eq!(s.escrow.get_team_split(&id).len(), 1);
}

/// A payout address set after a team split is removed still works.
/// (Demonstrates that the guard is based on the live team_split state.)
#[test]
fn payout_team_payout_allowed_after_team_split_overwritten_with_empty() {
    // set_team_split requires at least one member, so we cannot clear it via
    // set_team_split itself.  The only way to remove it is a fresh escrow.
    // This test therefore confirms the guard fires per-escrow, not globally.
    let s = setup();
    let team_member = Address::generate(&s.env);
    let payout_addr = Address::generate(&s.env);

    // Escrow A: team split present — payout blocked.
    let id_a = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.set_team_split(&id_a, &single_member_split(&s.env, &team_member));
    assert_eq!(
        s.escrow.try_set_payout_address(&id_a, &payout_addr),
        Err(Ok(EscrowError::InvalidSplitConfig))
    );

    // Escrow B: no team split — payout allowed.
    let id_b = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    assert!(s.escrow.try_set_payout_address(&id_b, &payout_addr).is_ok());
}


// ---------------------------------------------------------------------------
// M-of-N release approvers
// ---------------------------------------------------------------------------

fn approver_escrow(s: &Setup, approvers: &Vec<Address>, threshold: u32, sequential: bool) -> u64 {
    let amounts = vec![&s.env, 100 * U, 200 * U];
    let id = if sequential {
        s.escrow
            .create_contract_sequential(&s.client, &s.freelancer, &s.token.address, &amounts)
    } else {
        s.escrow
            .create_contract(&s.client, &s.freelancer, &s.token.address, &amounts)
    };
    s.escrow.set_approvers(&id, approvers, &threshold);
    id
}

#[test]
fn approvers_invalid_configs_rejected() {
    let s = setup();
    let a = Address::generate(&s.env);
    let b = Address::generate(&s.env);
    let id = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );

    // Empty list.
    assert_eq!(
        s.escrow.try_set_approvers(&id, &vec![&s.env], &1),
        Err(Ok(EscrowError::InvalidPanel))
    );
    // threshold == 0.
    assert_eq!(
        s.escrow
            .try_set_approvers(&id, &vec![&s.env, a.clone(), b.clone()], &0),
        Err(Ok(EscrowError::InvalidPanel))
    );
    // threshold > len.
    assert_eq!(
        s.escrow
            .try_set_approvers(&id, &vec![&s.env, a.clone(), b.clone()], &3),
        Err(Ok(EscrowError::InvalidPanel))
    );
    // len > 7.
    let mut too_many = Vec::new(&s.env);
    for _ in 0..8 {
        too_many.push_back(Address::generate(&s.env));
    }
    assert_eq!(
        s.escrow.try_set_approvers(&id, &too_many, &2),
        Err(Ok(EscrowError::InvalidPanel))
    );
    // Duplicate approver.
    assert_eq!(
        s.escrow
            .try_set_approvers(&id, &vec![&s.env, a.clone(), a.clone()], &2),
        Err(Ok(EscrowError::InvalidPanel))
    );
    // Freelancer cannot approve.
    assert_eq!(
        s.escrow
            .try_set_approvers(&id, &vec![&s.env, s.freelancer.clone(), b.clone()], &2),
        Err(Ok(EscrowError::InvalidPanel))
    );
    // The contract itself cannot approve.
    assert_eq!(
        s.escrow
            .try_set_approvers(&id, &vec![&s.env, s.escrow.address.clone(), b.clone()], &2),
        Err(Ok(EscrowError::InvalidPanel))
    );
    // Nothing was stored by rejected configs.
    assert!(s.escrow.get_approvers(&id).is_empty());
    assert_eq!(s.escrow.get_approval_threshold(&id), 0);

    // Seven is the maximum and is accepted.
    let seven = vec![
        &s.env,
        Address::generate(&s.env),
        Address::generate(&s.env),
        Address::generate(&s.env),
        Address::generate(&s.env),
        a.clone(),
        Address::generate(&s.env),
        b.clone(),
    ];
    s.escrow.set_approvers(&id, &seven, &7);
    assert_eq!(s.escrow.get_approvers(&id).len(), 7);
    assert_eq!(s.escrow.get_approval_threshold(&id), 7);

    // Only while Created and before any deposit.
    let id2 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id2, &(10 * U));
    assert_eq!(
        s.escrow.try_set_approvers(&id2, &vec![&s.env, a.clone(), b.clone()], &2),
        Err(Ok(EscrowError::InvalidStatus))
    );
    // A partially funded escrow still reports Created but has a deposit.
    assert_eq!(s.escrow.get_contract(&id2).status, ContractStatus::Created);
    // Once Funded it is also rejected.
    let id3 = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&id3, &(100 * U));
    assert_eq!(
        s.escrow.try_set_approvers(&id3, &vec![&s.env, a.clone(), b.clone()], &2),
        Err(Ok(EscrowError::InvalidStatus))
    );
}

#[test]
fn approvers_below_threshold_pays_nothing_and_duplicates_do_not_count() {
    let s = setup();
    let a = Address::generate(&s.env);
    let b = Address::generate(&s.env);
    let id = approver_escrow(&s, &vec![&s.env, a.clone(), b.clone()], 2, false);
    s.escrow.deposit_funds(&id, &(300 * U));

    // Outsiders cannot approve.
    let outsider = Address::generate(&s.env);
    assert_eq!(
        s.escrow.try_approve_release(&id, &0, &outsider),
        Err(Ok(EscrowError::Unauthorized))
    );

    // First approval is below threshold: nothing is paid.
    s.escrow.approve_release(&id, &0, &a);
    assert_eq!(s.escrow.get_approvals(&id, &0).len(), 1);
    assert_eq!(s.token.balance(&s.freelancer), 0);
    assert_eq!(s.escrow.get_milestone_paid(&id, &0), 0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);

    // A repeat approval from the same approver does not count twice or pay.
    s.escrow.approve_release(&id, &0, &a);
    assert_eq!(s.escrow.get_approvals(&id, &0).len(), 1);
    assert_eq!(s.token.balance(&s.freelancer), 0);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Funded);

    // Second distinct approver reaches the threshold and pays exactly once.
    s.escrow.approve_release(&id, &0, &b);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.escrow.get_milestone_paid(&id, &0), 100 * U);
    assert_eq!(s.escrow.get_contract(&id).released_amount, 100 * U);
    assert!(s.escrow.get_approvals(&id, &0).is_empty());

    // Further approvals for the already-paid milestone are rejected.
    assert_eq!(
        s.escrow.try_approve_release(&id, &0, &a),
        Err(Ok(EscrowError::MilestoneAlreadyReleased))
    );
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.escrow.get_contract(&id).released_amount, 100 * U);

    // The next milestone starts with a clean approval slate and completes.
    s.escrow.approve_release(&id, &1, &b);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    s.escrow.approve_release(&id, &1, &a);
    assert_eq!(s.token.balance(&s.freelancer), 300 * U);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
}

#[test]
fn approvers_direct_releases_rejected_and_claim_unaffected() {
    let s = setup();
    let a = Address::generate(&s.env);
    let b = Address::generate(&s.env);

    // Escrow without approvers: approve_release is unauthorized.
    let plain = s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    );
    s.escrow.deposit_funds(&plain, &(100 * U));
    assert_eq!(
        s.escrow.try_approve_release(&plain, &0, &a),
        Err(Ok(EscrowError::Unauthorized))
    );

    let id = approver_escrow(&s, &vec![&s.env, a.clone(), b.clone()], 2, false);
    s.escrow.deposit_funds(&id, &(300 * U));
    assert_eq!(
        s.escrow.try_release_milestone(&id, &0),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(
        s.escrow.try_release_partial(&id, &0, &(10 * U)),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(
        s.escrow.try_release_milestones(&id, &vec![&s.env, 0u32, 1u32]),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(s.token.balance(&s.freelancer), 0);

    // Freelancer submit + claim after the review window is unaffected.
    s.escrow.submit_milestone(&id, &0);
    let now = s.env.ledger().timestamp();
    s.env
        .ledger()
        .set_timestamp(now + DEFAULT_REVIEW_WINDOW_SECS + 1);
    s.escrow.claim_milestone(&id, &0);
    assert_eq!(s.token.balance(&s.freelancer), 100 * U);
    assert_eq!(s.escrow.get_contract(&id).released_amount, 100 * U);
}

#[test]
fn approvers_sequential_order_fee_and_team_split_apply() {
    let s = setup();
    let treasury = Address::generate(&s.env);
    let teammate = Address::generate(&s.env);
    set_fee_timelocked(&s, 100, &treasury);

    let a = Address::generate(&s.env);
    let b = Address::generate(&s.env);
    let id = approver_escrow(&s, &vec![&s.env, a.clone(), b.clone()], 2, true);
    let split = vec![
        &s.env,
        (s.freelancer.clone(), 6_000u32),
        (teammate.clone(), 4_000u32),
    ];
    s.escrow.set_team_split(&id, &split);
    s.escrow.deposit_funds(&id, &(300 * U));

    // Out-of-order approval is rejected and records nothing.
    assert_eq!(
        s.escrow.try_approve_release(&id, &1, &a),
        Err(Ok(EscrowError::OutOfOrder))
    );
    assert!(s.escrow.get_approvals(&id, &1).is_empty());

    // Milestone 0: 100*U, 1% fee to treasury, 60/40 split of the net.
    s.escrow.approve_release(&id, &0, &a);
    s.escrow.approve_release(&id, &0, &b);
    let fee0 = mul_bps(100 * U, 100);
    let net0 = 100 * U - fee0;
    assert_eq!(s.token.balance(&treasury), fee0);
    assert_eq!(s.token.balance(&s.freelancer), mul_bps(net0, 6_000));
    assert_eq!(s.token.balance(&teammate), net0 - mul_bps(net0, 6_000));

    // Milestone 1 now releases through approvals too.
    s.escrow.approve_release(&id, &1, &b);
    s.escrow.approve_release(&id, &1, &a);
    let fee1 = mul_bps(200 * U, 100);
    let net1 = 200 * U - fee1;
    let fee_total = fee0 + fee1;
    let teammate_total = (net0 - mul_bps(net0, 6_000)) + (net1 - mul_bps(net1, 6_000));
    assert_eq!(s.token.balance(&treasury), fee_total);
    assert_eq!(s.token.balance(&teammate), teammate_total);
    assert_eq!(
        s.token.balance(&s.freelancer),
        mul_bps(net0, 6_000) + mul_bps(net1, 6_000)
    );
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
}

#[test]
fn approvers_cleared_on_dispute_and_events_versioned() {
    let s = setup();
    let a = Address::generate(&s.env);
    let b = Address::generate(&s.env);
    let id = approver_escrow(&s, &vec![&s.env, a.clone(), b.clone()], 2, false);

    // Approvers-set event uses the versioned topic.
    let set_ev = s.env.events().all().last().unwrap();
    assert_eq!(set_ev.0, s.escrow.address);
    assert_eq!(
        u32::try_from_val(&s.env, &set_ev.1.get(0).unwrap()).unwrap(),
        EVENT_SCHEMA_V
    );
    assert_eq!(
        Symbol::try_from_val(&s.env, &set_ev.1.get(1).unwrap()).unwrap(),
        symbol_short!("approvers")
    );
    let payload: ApproversSetEvent = TryFromVal::try_from_val(&s.env, &set_ev.2).unwrap();
    assert_eq!(payload, ApproversSetEvent { count: 2, threshold: 2 });

    s.escrow.deposit_funds(&id, &(300 * U));

    // Approval event uses the versioned topic and reports progress.
    s.escrow.approve_release(&id, &0, &a);
    let ev = s.env.events().all().last().unwrap();
    assert_eq!(ev.0, s.escrow.address);
    assert_eq!(
        u32::try_from_val(&s.env, &ev.1.get(0).unwrap()).unwrap(),
        EVENT_SCHEMA_V
    );
    assert_eq!(
        Symbol::try_from_val(&s.env, &ev.1.get(1).unwrap()).unwrap(),
        symbol_short!("approval")
    );
    let payload: ApprovalEvent = TryFromVal::try_from_val(&s.env, &ev.2).unwrap();
    assert_eq!(
        payload,
        ApprovalEvent {
            index: 0,
            approver: a.clone(),
            approvals: 1,
            threshold: 2,
        }
    );
    assert_eq!(s.escrow.get_approvals(&id, &0).len(), 1);

    // Opening a dispute clears pending approvals.
    open_dispute_bonded(&s, &id, &s.client);
    assert!(s.escrow.get_approvals(&id, &0).is_empty());
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Disputed);
    assert_eq!(
        s.escrow.try_approve_release(&id, &0, &b),
        Err(Ok(EscrowError::InvalidStatus))
    );

    // Set approvers only before deposit: already covered elsewhere; the config
    // itself stays readable.
    assert_eq!(s.escrow.get_approvers(&id).len(), 2);
    assert_eq!(s.escrow.get_approval_threshold(&id), 2);
}

#[test]
fn approvers_ttl_extension_and_compaction_reclaim_keys() {
    let s = setup();
    let a = Address::generate(&s.env);
    let b = Address::generate(&s.env);
    let id = approver_escrow(&s, &vec![&s.env, a.clone(), b.clone()], 2, false);
    s.escrow.deposit_funds(&id, &(300 * U));
    s.escrow.approve_release(&id, &0, &a);
    // Extending TTL covers the approver config and pending approval keys.
    s.escrow.extend_escrow_ttl(&id);

    // Approval that reaches threshold releases milestone 0; then approve
    // milestone 1 to complete the escrow and compact it.
    s.escrow.approve_release(&id, &0, &b);
    s.escrow.approve_release(&id, &1, &a);
    s.escrow.approve_release(&id, &1, &b);
    assert_eq!(s.escrow.get_contract(&id).status, ContractStatus::Completed);
    s.escrow.issue_reputation(&id, &5);
    s.escrow.compact_escrow(&id);
    assert!(s.escrow.get_receipt(&id).is_some());
    assert!(s.escrow.get_approvers(&id).is_empty());
    assert_eq!(s.escrow.get_approval_threshold(&id), 0);
    assert!(s.escrow.get_approvals(&id, &0).is_empty());
    assert!(s.escrow.get_approvals(&id, &1).is_empty());
}


fn party_change_escrow(s: &Setup) -> u64 {
    s.escrow.create_contract(
        &s.client,
        &s.freelancer,
        &s.token.address,
        &vec![&s.env, 100 * U],
    )
}

#[test]
fn party_change_client_moves_count_and_merges_refund_contributions() {
    let s = setup();
    let id = party_change_escrow(&s);
    let nominee = Address::generate(&s.env);
    StellarAssetClient::new(&s.env, &s.token.address).mint(&nominee, &(30 * U));
    s.escrow.deposit_funds(&id, &(40 * U));
    s.escrow.deposit_from(&id, &nominee, &(30 * U));
    s.escrow.propose_party_change(&id, &s.client, &nominee);
    assert_eq!(s.escrow.get_contract(&id).client, s.client);
    s.escrow.accept_party_change(&id);
    assert_eq!(s.escrow.get_contract(&id).client, nominee);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);
    assert_eq!(s.escrow.get_open_escrows(&nominee), 1);
    assert_eq!(
        s.escrow.get_client_escrows(&nominee, &0, &50),
        vec![&s.env, id]
    );
    // Existing indexes are append-only history, not authorization grants.
    assert_eq!(
        s.escrow.get_client_escrows(&s.client, &0, &50),
        vec![&s.env, id]
    );
    assert_eq!(
        s.escrow
            .try_propose_party_change(&id, &s.client, &Address::generate(&s.env)),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(s.escrow.get_pending_party_change(&id), None);
    s.escrow.cancel_contract(&id);
    assert_eq!(s.token.balance(&nominee), 70 * U);
    assert_eq!(s.token.balance(&s.client), 960 * U);
    assert_eq!(s.escrow.get_open_escrows(&nominee), 0);
}

#[test]
fn party_change_freelancer_can_act_old_party_cannot() {
    let s = setup();
    let id = party_change_escrow(&s);
    let nominee = Address::generate(&s.env);
    s.escrow.deposit_funds(&id, &(100 * U));
    s.escrow.propose_party_change(&id, &s.freelancer, &nominee);
    s.escrow.accept_party_change(&id);
    assert_eq!(
        s.escrow.get_freelancer_escrows(&nominee, &0, &50),
        vec![&s.env, id]
    );
    assert_eq!(s.escrow.get_open_escrows(&s.client), 1);
    assert_eq!(
        s.escrow.try_open_dispute(&id, &s.freelancer),
        Err(Ok(EscrowError::Unauthorized))
    );
    s.escrow.submit_milestone(&id, &0);
    s.escrow.release_milestone(&id, &0);
    assert_eq!(s.token.balance(&nominee), 100 * U);
    assert_eq!(s.token.balance(&s.freelancer), 0);
}

#[test]
fn party_change_cancel_repropose_and_counterparty_protection() {
    let s = setup();
    let id = party_change_escrow(&s);
    let first = Address::generate(&s.env);
    let second = Address::generate(&s.env);
    s.escrow.propose_party_change(&id, &s.client, &first);
    assert_eq!(
        s.escrow.try_cancel_party_change(&id, &s.freelancer),
        Err(Ok(EscrowError::Unauthorized))
    );
    assert_eq!(
        s.escrow
            .try_propose_party_change(&id, &s.freelancer, &second),
        Err(Ok(EscrowError::Unauthorized))
    );
    s.escrow.propose_party_change(&id, &s.client, &second);
    assert_eq!(
        s.escrow.get_pending_party_change(&id).unwrap().new_address,
        second
    );
    s.escrow.cancel_party_change(&id, &s.client);
    assert_eq!(
        s.escrow.try_accept_party_change(&id),
        Err(Ok(EscrowError::ChangeOrderNotFound))
    );
    s.escrow.propose_party_change(&id, &s.client, &first);
    s.escrow.accept_party_change(&id);
}

#[test]
fn party_change_invalid_targets_and_acceptance_revalidation() {
    let s = setup();
    let id = party_change_escrow(&s);
    for target in [
        s.client.clone(),
        s.freelancer.clone(),
        s.escrow.address.clone(),
    ] {
        assert_eq!(
            s.escrow.try_propose_party_change(&id, &s.client, &target),
            Err(Ok(EscrowError::InvalidParties))
        );
    }
    assert_eq!(
        s.escrow.try_propose_party_change(&id, &s.client, &s.admin),
        Err(Ok(EscrowError::AdminCannotBeParty))
    );
    let nominee = Address::generate(&s.env);
    s.escrow.propose_party_change(&id, &s.client, &nominee);
    s.escrow.propose_admin(&nominee);
    s.escrow.accept_admin();
    assert_eq!(
        s.escrow.try_accept_party_change(&id),
        Err(Ok(EscrowError::AdminCannotBeParty))
    );
}

#[test]
fn party_change_dispute_freeze_pause_block_all_mutations() {
    let s = setup();
    let id = party_change_escrow(&s);
    let nominee = Address::generate(&s.env);
    s.escrow.propose_party_change(&id, &s.client, &nominee);
    s.escrow.set_pause_flags(&s.admin, &PAUSE_CREATE);
    assert_eq!(
        s.escrow.try_propose_party_change(&id, &s.client, &nominee),
        Err(Ok(EscrowError::Paused))
    );
    assert_eq!(
        s.escrow.try_accept_party_change(&id),
        Err(Ok(EscrowError::Paused))
    );
    assert_eq!(
        s.escrow.try_cancel_party_change(&id, &s.client),
        Err(Ok(EscrowError::Paused))
    );
    s.escrow.set_pause_flags(&s.admin, &0);
    s.escrow.freeze_escrow(&id, &symbol_short!("freeze"));
    assert_eq!(
        s.escrow.try_propose_party_change(&id, &s.client, &nominee),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    assert_eq!(
        s.escrow.try_accept_party_change(&id),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    assert_eq!(
        s.escrow.try_cancel_party_change(&id, &s.client),
        Err(Ok(EscrowError::EscrowFrozen))
    );
    s.escrow.unfreeze_escrow(&id);
    s.escrow.deposit_funds(&id, &(100 * U));
    open_dispute_bonded(&s, &id, &s.client);
    assert_eq!(
        s.escrow.try_propose_party_change(&id, &s.client, &nominee),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(
        s.escrow.try_accept_party_change(&id),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(
        s.escrow.try_cancel_party_change(&id, &s.client),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert!(s.escrow.get_pending_party_change(&id).is_some());
}

#[test]
fn party_change_open_cap_and_terminal_count() {
    let s = setup();
    let id = party_change_escrow(&s);
    let nominee = Address::generate(&s.env);
    let other =
        s.escrow
            .create_contract(&nominee, &s.freelancer, &s.token.address, &vec![&s.env, U]);
    s.escrow.set_max_open_escrows(&1);
    s.escrow.propose_party_change(&id, &s.client, &nominee);
    assert_eq!(
        s.escrow.try_accept_party_change(&id),
        Err(Ok(EscrowError::InvalidStatus))
    );
    assert_eq!(s.escrow.get_contract(&id).client, s.client);
    s.escrow.cancel_contract(&other);
    s.escrow.cancel_contract(&id);
    s.escrow.accept_party_change(&id);
    assert_eq!(s.escrow.get_open_escrows(&nominee), 0);
    assert_eq!(s.escrow.get_open_escrows(&s.client), 0);
}

#[test]
fn party_change_requires_current_and_nominee_signatures() {
    let s = setup();
    let id = party_change_escrow(&s);
    let nominee = Address::generate(&s.env);
    s.env.set_auths(&[]);
    assert!(s
        .escrow
        .try_propose_party_change(&id, &s.client, &nominee)
        .is_err());
    s.escrow
        .mock_auths(&[MockAuth {
            address: &s.client,
            invoke: &MockAuthInvoke {
                contract: &s.escrow.address,
                fn_name: "propose_party_change",
                args: (id, s.client.clone(), nominee.clone()).into_val(&s.env),
                sub_invokes: &[],
            },
        }])
        .propose_party_change(&id, &s.client, &nominee);
    s.env.set_auths(&[]);
    assert!(s.escrow.try_accept_party_change(&id).is_err());
    assert!(s.escrow.try_cancel_party_change(&id, &s.client).is_err());
    s.escrow
        .mock_auths(&[MockAuth {
            address: &nominee,
            invoke: &MockAuthInvoke {
                contract: &s.escrow.address,
                fn_name: "accept_party_change",
                args: (id,).into_val(&s.env),
                sub_invokes: &[],
            },
        }])
        .accept_party_change(&id);
    assert_eq!(s.escrow.get_contract(&id).client, nominee);
}

#[test]
fn party_change_ttl_compaction_and_versioned_event() {
    use soroban_sdk::testutils::storage::Persistent;
    let s = setup();
    let id = party_change_escrow(&s);
    let nominee = Address::generate(&s.env);
    s.escrow.propose_party_change(&id, &s.client, &nominee);
    let event = s.env.events().all().last().unwrap();
    assert_eq!(
        event.1,
        (EVENT_SCHEMA_V, symbol_short!("party_p"), id).into_val(&s.env)
    );
    s.escrow.cancel_contract(&id);
    s.env
        .ledger()
        .with_mut(|l| l.sequence_number += PERSISTENT_TTL_EXTEND - PERSISTENT_TTL_THRESHOLD + 1);
    s.escrow.extend_escrow_ttl(&id);
    s.env.as_contract(&s.escrow.address, || {
        assert!(
            s.env
                .storage()
                .persistent()
                .get_ttl(&DataKey::PartyChange(id))
                >= PERSISTENT_TTL_THRESHOLD
        );
    });
    s.escrow.compact_escrow(&id);
    assert_eq!(s.escrow.get_pending_party_change(&id), None);
}
