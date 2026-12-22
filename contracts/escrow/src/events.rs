use soroban_sdk::{contracttype, symbol_short, Address, Env};

use crate::{ContractStatus, EVENT_SCHEMA_VERSION};

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EscrowSettledV2 {
    pub contract_id: u64,
    pub to_freelancer: i128,
    pub to_client: i128,
    pub status: ContractStatus,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StreamToppedUpV2 {
    pub contract_id: u64,
    pub from: Address,
    pub amount: i128,
    pub funded_amount: i128,
    pub status: ContractStatus,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EarlyExitApprovedV2 {
    pub contract_id: u64,
    pub approved_by: Address,
    pub refund: i128,
    pub status: ContractStatus,
}

pub fn publish_escrow_settled_v2(env: &Env, id: u64, payload: &EscrowSettledV2) {
    env.events().publish(
        (symbol_short!("settle"), EVENT_SCHEMA_VERSION, id),
        payload.clone(),
    );
}

pub fn publish_stream_topped_up_v2(env: &Env, id: u64, payload: &StreamToppedUpV2) {
    env.events().publish(
        (symbol_short!("top_up"), EVENT_SCHEMA_VERSION, id),
        payload.clone(),
    );
}

pub fn publish_early_exit_approved_v2(env: &Env, id: u64, payload: &EarlyExitApprovedV2) {
    env.events().publish(
        (symbol_short!("early_exit"), EVENT_SCHEMA_VERSION, id),
        payload.clone(),
    );
}
