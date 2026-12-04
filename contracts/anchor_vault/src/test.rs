use super::*;
use soroban_sdk::{
    testutils::{Address as _, MockAuth, MockAuthInvoke},
    token::{Client as TokenClient, StellarAssetClient},
    BytesN, Env, IntoVal,
};

fn setup_env() -> (Env, Address, Address, Address, Address, Address) {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let operator = Address::generate(&env);
    let user = Address::generate(&env);
    let token_admin = Address::generate(&env);

    let sac = env.register_stellar_asset_contract_v2(token_admin);
    let token_id = sac.address();

    let vault_id = env.register(AnchorVaultContract, ());
    let client = AnchorVaultContractClient::new(&env, &vault_id);
    client.initialize(&admin, &operator, &token_id);

    (env, admin, operator, user, token_id, vault_id)
}

#[test]
fn test_initialize_prevents_reinitialization() {
    let (env, admin, operator, _, token_id, vault_id) = setup_env();
    let client = AnchorVaultContractClient::new(&env, &vault_id);

    let second = client.try_initialize(&admin, &operator, &token_id);
    assert!(matches!(second, Err(Ok(VaultError::AlreadyInitialized))));
}

#[test]
fn test_fund_and_settle_deposit_updates_balances_and_stats() {
    let (env, admin, _, user, token_id, vault_id) = setup_env();
    let client = AnchorVaultContractClient::new(&env, &vault_id);
    let sac_admin = StellarAssetClient::new(&env, &token_id);
    let token_client = TokenClient::new(&env, &token_id);

    sac_admin.mint(&admin, &1_000_0000000);
    let new_balance = client.fund_vault(&admin, &500_0000000);
    assert_eq!(new_balance, 500_0000000);

    let tx_id = BytesN::from_array(&env, &[7_u8; 32]);
    let record = client.settle_deposit(&tx_id, &user, &199_0000000, &1_0000000);

    assert_eq!(record.kind, SettlementKind::Deposit);
    assert_eq!(record.account, user);
    assert_eq!(record.amount, 199_0000000);
    assert_eq!(record.fee, 1_0000000);

    assert_eq!(token_client.balance(&user), 199_0000000);
    assert_eq!(token_client.balance(&vault_id), 301_0000000);

    let stored = client.get_settlement(&tx_id).expect("settlement record must persist");
    assert_eq!(stored, record);

    let stats = client.get_stats();
    assert_eq!(stats.vault_balance, 301_0000000);
    assert_eq!(stats.total_deposits, 199_0000000);
    assert_eq!(stats.total_fees, 1_0000000);
    assert!(!stats.paused);
}

#[test]
fn test_duplicate_deposit_settlement_is_rejected() {
    let (env, admin, _, user, token_id, vault_id) = setup_env();
    let client = AnchorVaultContractClient::new(&env, &vault_id);
    let sac_admin = StellarAssetClient::new(&env, &token_id);

    sac_admin.mint(&admin, &500_0000000);
    client.fund_vault(&admin, &500_0000000);

    let tx_id = BytesN::from_array(&env, &[42_u8; 32]);
    client.settle_deposit(&tx_id, &user, &100_0000000, &5000000);

    let duplicate = client.try_settle_deposit(&tx_id, &user, &100_0000000, &5000000);
    assert!(matches!(duplicate, Err(Ok(VaultError::DuplicateSettlement))));
}

#[test]
fn test_insufficient_liquidity_is_rejected() {
    let (env, _, _, user, _, vault_id) = setup_env();
    let client = AnchorVaultContractClient::new(&env, &vault_id);

    let tx_id = BytesN::from_array(&env, &[9_u8; 32]);
    let res = client.try_settle_deposit(&tx_id, &user, &50_0000000, &0);
    assert!(matches!(res, Err(Ok(VaultError::InsufficientLiquidity))));
}

#[test]
fn test_record_withdrawal_transfers_tokens_into_vault() {
    let (env, _, _, user, token_id, vault_id) = setup_env();
    let client = AnchorVaultContractClient::new(&env, &vault_id);
    let sac_admin = StellarAssetClient::new(&env, &token_id);
    let token_client = TokenClient::new(&env, &token_id);

    sac_admin.mint(&user, &300_0000000);

    let tx_id = BytesN::from_array(&env, &[11_u8; 32]);
    let record = client.record_withdrawal(&tx_id, &user, &100_0000000, &5000000);

    assert_eq!(record.kind, SettlementKind::Withdrawal);
    assert_eq!(token_client.balance(&user), 200_0000000);
    assert_eq!(token_client.balance(&vault_id), 100_0000000);

    let stats = client.get_stats();
    assert_eq!(stats.total_withdrawals, 100_0000000);
    assert_eq!(stats.total_fees, 5000000);

    let dup = client.try_record_withdrawal(&tx_id, &user, &100_0000000, &5000000);
    assert!(matches!(dup, Err(Ok(VaultError::DuplicateSettlement))));
}

#[test]
fn test_pause_circuit_breaker_blocks_settlements_until_unpaused() {
    let (env, admin, _, user, token_id, vault_id) = setup_env();
    let client = AnchorVaultContractClient::new(&env, &vault_id);
    let sac_admin = StellarAssetClient::new(&env, &token_id);

    sac_admin.mint(&admin, &200_0000000);
    client.fund_vault(&admin, &200_0000000);

    client.set_paused(&true);
    assert!(client.get_stats().paused);

    let tx_id = BytesN::from_array(&env, &[99_u8; 32]);
    let blocked = client.try_settle_deposit(&tx_id, &user, &50_0000000, &0);
    assert!(matches!(blocked, Err(Ok(VaultError::ContractPaused))));

    client.set_paused(&false);
    let settled = client.settle_deposit(&tx_id, &user, &50_0000000, &0);
    assert_eq!(settled.amount, 50_0000000);
}

#[test]
fn test_operator_rotation_updates_required_signer() {
    let (env, admin, _, user, token_id, vault_id) = setup_env();
    let client = AnchorVaultContractClient::new(&env, &vault_id);
    let sac_admin = StellarAssetClient::new(&env, &token_id);

    sac_admin.mint(&admin, &200_0000000);
    client.fund_vault(&admin, &200_0000000);

    let rotated_operator = Address::generate(&env);
    client.set_operator(&rotated_operator);

    let tx_id = BytesN::from_array(&env, &[77_u8; 32]);
    client.settle_deposit(&tx_id, &user, &25_0000000, &0);

    assert!(
        env.auths()
            .iter()
            .any(|(authorized_addr, _)| authorized_addr == &rotated_operator),
        "Rotated operator must be the required signer for settlement"
    );
}

/// Funds the vault with 500 tokens and accrues 3 tokens of fees via one settled deposit
/// (fee 1) and one recorded withdrawal (fee 2). Returns the vault balance afterwards.
fn accrue_fees(env: &Env, admin: &Address, user: &Address, token_id: &Address, vault_id: &Address) {
    let client = AnchorVaultContractClient::new(env, vault_id);
    let sac_admin = StellarAssetClient::new(env, token_id);

    sac_admin.mint(admin, &500_0000000);
    sac_admin.mint(user, &100_0000000);
    client.fund_vault(admin, &500_0000000);
    client.settle_deposit(
        &BytesN::from_array(env, &[1_u8; 32]),
        user,
        &50_0000000,
        &1_0000000,
    );
    client.record_withdrawal(
        &BytesN::from_array(env, &[2_u8; 32]),
        user,
        &20_0000000,
        &2_0000000,
    );
}

#[test]
fn test_withdraw_fees_sweeps_accrued_fees_without_touching_principal() {
    let (env, admin, _, user, token_id, vault_id) = setup_env();
    let client = AnchorVaultContractClient::new(&env, &vault_id);
    let token_client = TokenClient::new(&env, &token_id);
    accrue_fees(&env, &admin, &user, &token_id, &vault_id);

    let treasury = Address::generate(&env);
    let balance_before = token_client.balance(&vault_id);
    assert_eq!(client.get_accrued_fees(), 3_0000000);

    let remaining = client.withdraw_fees(&treasury, &1_0000000);
    assert_eq!(remaining, 2_0000000);
    assert_eq!(token_client.balance(&treasury), 1_0000000);
    assert_eq!(token_client.balance(&vault_id), balance_before - 1_0000000);
    assert_eq!(client.get_accrued_fees(), 2_0000000);

    // Lifetime fee total is unchanged; only the unwithdrawn portion shrinks.
    assert_eq!(client.get_stats().total_fees, 3_0000000);

    let remaining = client.withdraw_fees(&treasury, &2_0000000);
    assert_eq!(remaining, 0);
    assert_eq!(token_client.balance(&treasury), 3_0000000);
    assert_eq!(client.get_accrued_fees(), 0);
}

#[test]
fn test_withdraw_fees_rejects_invalid_and_excess_amounts() {
    let (env, admin, _, user, token_id, vault_id) = setup_env();
    let client = AnchorVaultContractClient::new(&env, &vault_id);
    let token_client = TokenClient::new(&env, &token_id);
    accrue_fees(&env, &admin, &user, &token_id, &vault_id);
    let treasury = Address::generate(&env);

    let zero = client.try_withdraw_fees(&treasury, &0);
    assert!(matches!(zero, Err(Ok(VaultError::InvalidAmount))));
    let negative = client.try_withdraw_fees(&treasury, &-1);
    assert!(matches!(negative, Err(Ok(VaultError::InvalidAmount))));

    // The vault holds far more than 3 tokens of principal, but only accrued fees are sweepable.
    let balance_before = token_client.balance(&vault_id);
    let over = client.try_withdraw_fees(&treasury, &3_0000001);
    assert!(matches!(over, Err(Ok(VaultError::InsufficientLiquidity))));
    let principal = client.try_withdraw_fees(&treasury, &balance_before);
    assert!(matches!(principal, Err(Ok(VaultError::InsufficientLiquidity))));

    // Already-swept fees cannot be withdrawn twice.
    client.withdraw_fees(&treasury, &3_0000000);
    let again = client.try_withdraw_fees(&treasury, &1);
    assert!(matches!(again, Err(Ok(VaultError::InsufficientLiquidity))));

    assert_eq!(token_client.balance(&treasury), 3_0000000);
    assert_eq!(token_client.balance(&vault_id), balance_before - 3_0000000);
}

#[test]
fn test_withdraw_fees_rejected_when_token_balance_below_accrued_fees() {
    let (env, admin, operator, user, token_id, vault_id) = setup_env();
    let client = AnchorVaultContractClient::new(&env, &vault_id);
    let sac_admin = StellarAssetClient::new(&env, &token_id);
    let token_client = TokenClient::new(&env, &token_id);
    let _ = operator;

    // Fund 10, pay out 9.5 with a fee of 5 booked: accrued (5) exceeds balance (0.5).
    sac_admin.mint(&admin, &10_0000000);
    client.fund_vault(&admin, &10_0000000);
    client.settle_deposit(
        &BytesN::from_array(&env, &[3_u8; 32]),
        &user,
        &9_5000000,
        &5_0000000,
    );
    assert_eq!(client.get_accrued_fees(), 5_0000000);
    assert_eq!(token_client.balance(&vault_id), 5000000);

    let treasury = Address::generate(&env);
    let res = client.try_withdraw_fees(&treasury, &1_0000000);
    assert!(matches!(res, Err(Ok(VaultError::InsufficientLiquidity))));
    assert_eq!(client.get_accrued_fees(), 5_0000000);
}

#[test]
fn test_withdraw_fees_allowed_while_paused_but_settlements_stay_blocked() {
    let (env, admin, _, user, token_id, vault_id) = setup_env();
    let client = AnchorVaultContractClient::new(&env, &vault_id);
    let token_client = TokenClient::new(&env, &token_id);
    accrue_fees(&env, &admin, &user, &token_id, &vault_id);
    let treasury = Address::generate(&env);

    client.set_paused(&true);
    assert!(client.get_stats().paused);

    // Operational settlement flows are halted...
    let deposit = client.try_settle_deposit(
        &BytesN::from_array(&env, &[8_u8; 32]),
        &user,
        &1_0000000,
        &0,
    );
    assert!(matches!(deposit, Err(Ok(VaultError::ContractPaused))));
    let withdrawal = client.try_record_withdrawal(
        &BytesN::from_array(&env, &[9_u8; 32]),
        &user,
        &2_0000000,
        &1,
    );
    assert!(matches!(withdrawal, Err(Ok(VaultError::ContractPaused))));

    // ...but the admin can still sweep accrued fees.
    let remaining = client.withdraw_fees(&treasury, &3_0000000);
    assert_eq!(remaining, 0);
    assert_eq!(token_client.balance(&treasury), 3_0000000);
    assert!(client.get_stats().paused);
}

#[test]
fn test_withdraw_fees_requires_admin_auth_even_while_paused() {
    let (env, admin, _, user, token_id, vault_id) = setup_env();
    let client = AnchorVaultContractClient::new(&env, &vault_id);
    let token_client = TokenClient::new(&env, &token_id);
    accrue_fees(&env, &admin, &user, &token_id, &vault_id);
    let treasury = Address::generate(&env);
    let attacker = Address::generate(&env);
    let amount = 1_0000000_i128;

    let call_as = |signer: &Address| {
        client
            .mock_auths(&[MockAuth {
                address: signer,
                invoke: &MockAuthInvoke {
                    contract: &vault_id,
                    fn_name: "withdraw_fees",
                    args: (&treasury, amount).into_val(&env),
                    sub_invokes: &[],
                },
            }])
            .try_withdraw_fees(&treasury, &amount)
    };

    // Not paused: a non-admin signer is rejected.
    assert!(call_as(&attacker).is_err());
    // The operator is not the admin either.
    let operator_signer = Address::generate(&env);
    assert!(call_as(&operator_signer).is_err());

    // Paused: a non-admin signer is still rejected.
    client.set_paused(&true);
    assert!(call_as(&attacker).is_err());
    assert_eq!(token_client.balance(&treasury), 0);
    assert_eq!(client.get_accrued_fees(), 3_0000000);

    // The real admin succeeds under the same conditions.
    assert!(call_as(&admin).is_ok());
    assert_eq!(token_client.balance(&treasury), amount);
}

#[test]
fn test_withdraw_fees_requires_initialized_vault() {
    let env = Env::default();
    env.mock_all_auths();
    let vault_id = env.register(AnchorVaultContract, ());
    let client = AnchorVaultContractClient::new(&env, &vault_id);

    let res = client.try_withdraw_fees(&Address::generate(&env), &1);
    assert!(matches!(res, Err(Ok(VaultError::NotInitialized))));
}
