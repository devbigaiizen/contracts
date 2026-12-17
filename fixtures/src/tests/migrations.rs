use super::*;
use mierkhat_migration::{MigrationClient, MigrationIntent, MigrationProfile};
use soroban_sdk::{vec, TryFromVal, Val};
const MIGRATION: &[u8] =
    include_bytes!("../../../target/wasm32v1-none/release/mierkhat_migration.wasm");

fn setup(multi_destination: bool) -> (Fixture, Address, Address, MigrationIntent) {
    setup_destination(multi_destination, None)
}

// `settlement_first` puts the settlement token (the intermediary every
// conversion passes through) in the destination vault's own asset list,
// either before or after the other deposit asset.
fn setup_destination(
    multi_destination: bool,
    settlement_first: Option<bool>,
) -> (Fixture, Address, Address, MigrationIntent) {
    let f = fixture(false, multi_destination);
    let e = &f.env;
    e.mock_all_auths();
    let admin = Address::generate(e);
    let extra = e
        .register_stellar_asset_contract_v2(admin.clone())
        .address();
    token::StellarAssetClient::new(e, &extra).mint(&f.owner, &1_000_000_000_000);
    router::Client::new(e, &f.profile.router.address).add_liquidity(
        &f.settlement,
        &extra,
        &100_000_000_000,
        &100_000_000_000,
        &1,
        &1,
        &f.owner,
        &2000,
    );
    let assets = match settlement_first {
        Some(true) => vec![e, f.settlement.clone(), extra],
        Some(false) => vec![e, extra, f.settlement.clone()],
        None if multi_destination => vec![e, f.assets.get(0).unwrap(), extra],
        None => vec![e, f.settlement.clone()],
    };
    let configs = assets
        .iter()
        .map(|a| vault::AssetStrategySet {
            address: a,
            strategies: vec![e],
        })
        .collect::<std::vec::Vec<_>>();
    let destination = e.register(
        vault::WASM,
        (
            Vec::from_slice(e, &configs),
            Map::from_array(
                e,
                [
                    (0u32, admin.clone()),
                    (1, admin.clone()),
                    (2, admin.clone()),
                    (3, admin.clone()),
                ],
            ),
            0u32,
            admin,
            0u32,
            f.profile.router.address.clone(),
            Map::from_array(
                e,
                [
                    (
                        String::from_str(e, "name"),
                        String::from_str(e, "Destination"),
                    ),
                    (String::from_str(e, "symbol"), String::from_str(e, "DST")),
                ],
            ),
            false,
        ),
    );
    let amounts = assets
        .iter()
        .map(|_| 10_000_000_000i128)
        .collect::<std::vec::Vec<_>>();
    vault::Client::new(e, &destination).deposit(
        &Vec::from_slice(e, &amounts),
        &Vec::from_slice(e, &amounts),
        &f.owner,
        &false,
    );
    let routes = assets
        .iter()
        .map(|a| mierkhat_migration::AssetRoute {
            asset: a.clone(),
            pair: if a == f.settlement {
                vec![e]
            } else {
                let pair_address = router::Client::new(e, &f.profile.router.address)
                    .router_pair_for(&a, &f.settlement);
                let p = pin(e, &pair_address, pair::WASM);
                vec![
                    e,
                    mierkhat_migration::CodePin {
                        address: p.address,
                        wasm_hash: p.wasm_hash,
                    },
                ]
            },
        })
        .collect::<std::vec::Vec<_>>();
    // Convert identical ABI structures through XDR values, without linking either executable.
    let value: Val = f.profile.clone().into_val(e);
    let source = mierkhat_migration::RouteProfile::try_from_val(e, &value).unwrap();
    let dest_pin = pin(e, &destination, vault::WASM);
    let profile = MigrationProfile {
        source,
        destination: mierkhat_migration::CodePin {
            address: dest_pin.address,
            wasm_hash: dest_pin.wasm_hash,
        },
        destination_assets: Vec::from_slice(e, &routes),
    };
    let guard = e.register(MIGRATION, (profile,));
    let value: Val = f.intent.clone().into_val(e);
    let mut exit = mierkhat_migration::ExitIntent::try_from_val(e, &value).unwrap();
    exit.guard = guard.clone();
    exit.profile_hash = MigrationClient::new(e, &guard).profile_hash();
    let draft = MigrationIntent {
        exit,
        convert_inputs: match settlement_first {
            // The intermediary is already held, so only the other asset
            // is bought with it. Its own entry must stay zero.
            Some(true) => vec![e, 0, 400_000_000],
            Some(false) => vec![e, 400_000_000, 0],
            None if multi_destination => vec![e, 400_000_000, 400_000_000],
            None => vec![e, 0],
        },
        min_deposit: if multi_destination {
            vec![e, 1, 1]
        } else {
            vec![e, 1]
        },
        min_destination_shares: 1,
    };
    e.mock_auths(&[]);
    (f, destination, guard, draft)
}
fn auth(f: &Fixture, guard: &Address, draft: &MigrationIntent) {
    f.env.mock_auths(&[MockAuth {
        address: &f.owner,
        invoke: &MockAuthInvoke {
            contract: guard,
            fn_name: "execute_migration",
            args: (draft.clone(),).into_val(&f.env),
            sub_invokes: &[MockAuthInvoke {
                contract: &f.vault,
                fn_name: "transfer",
                args: (f.owner.clone(), guard.clone(), draft.exit.shares).into_val(&f.env),
                sub_invokes: &[],
            }],
        },
    }]);
}
#[test]
fn partial_migrations_preserve_remainders_and_refund_every_asset() {
    for multi in [false, true] {
        let (f, destination, guard, draft) = setup(multi);
        let e = &f.env;
        let before = token::Client::new(e, &f.vault).balance(&f.owner);
        let dest_before = token::Client::new(e, &destination).balance(&f.owner);
        // Donations include source and destination shares as well as tracked SAC assets.
        let tokens = vec![
            e,
            f.assets.get(0).unwrap(),
            f.settlement.clone(),
            f.vault.clone(),
            destination.clone(),
        ];
        for token_address in tokens.iter() {
            token::Client::new(e, &token_address)
                .mock_auths(&[MockAuth {
                    address: &f.owner,
                    invoke: &MockAuthInvoke {
                        contract: &token_address,
                        fn_name: "transfer",
                        args: (f.owner.clone(), guard.clone(), 12345i128).into_val(e),
                        sub_invokes: &[],
                    },
                }])
                .transfer(&f.owner, &guard, &12345);
        }
        auth(&f, &guard, &draft);
        let receipt = MigrationClient::new(e, &guard).execute_migration(&draft);
        assert_eq!(
            token::Client::new(e, &f.vault).balance(&f.owner),
            before - 12345 - draft.exit.shares
        );
        assert_eq!(
            token::Client::new(e, &destination).balance(&f.owner),
            dest_before - 12345 + receipt.destination_shares
        );
        assert!(receipt.destination_shares > 0 && before - draft.exit.shares > 0);
        for token_address in tokens.iter() {
            assert_eq!(token::Client::new(e, &token_address).balance(&guard), 12345);
        }
        assert!(MigrationClient::new(e, &guard)
            .try_execute_migration(&draft)
            .is_err());
    }
}
#[test]
fn destination_minimum_failure_reverts_every_ledger_entry() {
    let (f, _, guard, mut draft) = setup(true);
    draft.min_destination_shares = 100_000_000_000_000;
    auth(&f, &guard, &draft);
    let before = f.env.to_snapshot().ledger;
    assert_eq!(
        MigrationClient::new(&f.env, &guard).try_execute_migration(&draft),
        Err(Ok(soroban_sdk::Error::from_contract_error(1012)))
    );
    assert_eq!(before, f.env.to_snapshot().ledger);
    draft.min_destination_shares = 1;
    auth(&f, &guard, &draft);
    MigrationClient::new(&f.env, &guard).execute_migration(&draft);
}

#[test]
fn migration_deadlines_are_exclusive_and_rejection_preserves_full_state() {
    for multi in [false, true] {
        for expire_time in [false, true] {
            let (f, _, guard, draft) = setup(multi);
            auth(&f, &guard, &draft);
            f.env.ledger().with_mut(|ledger| {
                if expire_time {
                    ledger.timestamp = draft.exit.valid_before_time;
                } else {
                    ledger.sequence_number = draft.exit.valid_before_ledger;
                }
            });
            let before = f.env.to_snapshot().ledger;
            assert_eq!(
                MigrationClient::new(&f.env, &guard).try_execute_migration(&draft),
                Err(Ok(soroban_sdk::Error::from_contract_error(1003)))
            );
            assert_eq!(before, f.env.to_snapshot().ledger);
        }
    }
}

#[test]
fn migration_succeeds_at_the_last_valid_time_and_ledger() {
    for multi in [false, true] {
        let (f, destination, guard, draft) = setup(multi);
        auth(&f, &guard, &draft);
        f.env.ledger().with_mut(|ledger| {
            ledger.timestamp = draft.exit.valid_before_time - 1;
            ledger.sequence_number = draft.exit.valid_before_ledger - 1;
        });
        let source_before = token::Client::new(&f.env, &f.vault).balance(&f.owner);
        let destination_before = token::Client::new(&f.env, &destination).balance(&f.owner);
        let receipt = MigrationClient::new(&f.env, &guard).execute_migration(&draft);
        assert_eq!(receipt.timestamp, draft.exit.valid_before_time - 1);
        assert_eq!(receipt.ledger, draft.exit.valid_before_ledger - 1);
        assert_eq!(
            token::Client::new(&f.env, &f.vault).balance(&f.owner),
            source_before - draft.exit.shares
        );
        assert_eq!(
            token::Client::new(&f.env, &destination).balance(&f.owner),
            destination_before + receipt.destination_shares
        );
    }
}
#[test]
fn missing_auth_expiry_and_overspending_are_rejected() {
    let (f, _, guard, draft) = setup(true);
    let before = f.env.to_snapshot().ledger;
    assert!(MigrationClient::new(&f.env, &guard)
        .try_execute_migration(&draft)
        .is_err());
    assert_eq!(before, f.env.to_snapshot().ledger);
    let mut invalid = draft.clone();
    invalid.exit.valid_before_time = 1000;
    auth(&f, &guard, &invalid);
    let before = f.env.to_snapshot().ledger;
    assert!(MigrationClient::new(&f.env, &guard)
        .try_execute_migration(&invalid)
        .is_err());
    assert_eq!(before, f.env.to_snapshot().ledger);
    invalid = draft.clone();
    invalid.convert_inputs = vec![&f.env, i128::MAX, 0];
    auth(&f, &guard, &invalid);
    let before = f.env.to_snapshot().ledger;
    assert!(MigrationClient::new(&f.env, &guard)
        .try_execute_migration(&invalid)
        .is_err());
    assert_eq!(before, f.env.to_snapshot().ledger);
}

#[test]
fn changed_destination_code_or_strategy_rejects_before_spending() {
    for strategy in [false, true] {
        let (f, destination, guard, draft) = setup(true);
        if strategy {
            let mut first = vault::Client::new(&f.env, &destination)
                .get_assets()
                .get(0)
                .unwrap();
            first.strategies = vec![
                &f.env,
                vault::Strategy {
                    address: Address::generate(&f.env),
                    name: String::from_str(&f.env, "Unsupported strategy"),
                    paused: false,
                },
            ];
            f.env.as_contract(&destination, || {
                f.env
                    .storage()
                    .instance()
                    .set(&VaultFixtureKey::AssetStrategySet(0), &first)
            });
        } else {
            let hash = f.env.deployer().upload_contract_wasm(router::WASM);
            f.env.as_contract(&destination, || {
                f.env.deployer().update_current_contract_wasm(hash)
            });
        }
        auth(&f, &guard, &draft);
        let before = f.env.to_snapshot().ledger;
        assert_eq!(
            MigrationClient::new(&f.env, &guard).try_execute_migration(&draft),
            Err(Ok(soroban_sdk::Error::from_contract_error(1007)))
        );
        assert_eq!(before, f.env.to_snapshot().ledger);
    }
}

#[test]
fn malformed_deposit_vectors_and_wrong_recipient_roll_back() {
    let (f, _, guard, draft) = setup(true);
    for case in 0..3 {
        let mut bad = draft.clone();
        match case {
            0 => bad.min_deposit = vec![&f.env, 1],
            1 => bad.min_deposit = vec![&f.env, 0, 1],
            _ => bad.exit.recipient = Address::generate(&f.env),
        }
        auth(&f, &guard, &bad);
        let before = f.env.to_snapshot().ledger;
        assert!(MigrationClient::new(&f.env, &guard)
            .try_execute_migration(&bad)
            .is_err());
        assert_eq!(before, f.env.to_snapshot().ledger);
    }
}

#[test]
fn intermediary_deposit_asset_is_spent_and_refunded_once_in_either_order() {
    // (received, destination shares, settlement deposited, other deposited,
    //  other converted, settlement refund, other refund)
    let mut totals = std::vec::Vec::new();
    for settlement_first in [true, false] {
        let (f, destination, guard, draft) = setup_destination(true, Some(settlement_first));
        let e = &f.env;
        let settlement_at = if settlement_first { 0 } else { 1 };
        let other_at = 1 - settlement_at;
        let spend = draft.convert_inputs.get(other_at).unwrap();
        assert_eq!(draft.convert_inputs.get(settlement_at), Some(0));
        assert!(spend > 0);

        // Baseline balances, taken before any move is attempted.
        let owner_settlement = token::Client::new(e, &f.settlement).balance(&f.owner);
        let guard_settlement = token::Client::new(e, &f.settlement).balance(&guard);
        let owner_destination = token::Client::new(e, &destination).balance(&f.owner);

        // A rejected move first: nothing may move, and the same intent
        // must still be usable afterwards.
        let mut rejected = draft.clone();
        rejected.min_destination_shares = 100_000_000_000_000;
        auth(&f, &guard, &rejected);
        let before = e.to_snapshot().ledger;
        assert_eq!(
            MigrationClient::new(e, &guard).try_execute_migration(&rejected),
            Err(Ok(soroban_sdk::Error::from_contract_error(1012)))
        );
        assert_eq!(before, e.to_snapshot().ledger);

        auth(&f, &guard, &draft);
        let receipt = MigrationClient::new(e, &guard).execute_migration(&draft);

        // The intermediary appears once in the tracked refund list, even
        // though it is both the conversion currency and a deposit asset.
        assert_eq!(
            receipt
                .refund_assets
                .iter()
                .filter(|asset| *asset == f.settlement)
                .count(),
            1
        );
        let refund_at = receipt.refund_assets.first_index_of(&f.settlement).unwrap();
        let settlement_refund = receipt.refunds.get(refund_at).unwrap();
        let mut other_refund = None;
        for (i, asset) in receipt.refund_assets.iter().enumerate() {
            if asset != f.settlement && asset != f.assets.get(0).unwrap() {
                other_refund = receipt.refunds.get(i as u32);
            }
        }
        let other_refund = other_refund.unwrap();
        let settlement_deposited = receipt.deposited.get(settlement_at).unwrap();
        let other_deposited = receipt.deposited.get(other_at).unwrap();
        let other_converted = receipt.converted.get(other_at).unwrap();
        assert_eq!(receipt.converted.get(settlement_at), Some(0));
        assert!(settlement_deposited > 0 && settlement_refund > 0);

        // Every unit of the intermediary that arrived is accounted for
        // exactly once: bought the other asset, deposited as itself, or
        // refunded. A double count in any leg breaks this identity.
        assert_eq!(
            receipt.received,
            spend + settlement_deposited + settlement_refund
        );
        // The other asset likewise: what the conversion produced was
        // either deposited or refunded, nothing more.
        assert_eq!(other_converted, other_deposited + other_refund);

        // Balances agree with the receipt, against the baseline above.
        assert_eq!(
            token::Client::new(e, &f.settlement).balance(&f.owner),
            owner_settlement + settlement_refund
        );
        assert_eq!(
            token::Client::new(e, &f.settlement).balance(&guard),
            guard_settlement
        );
        assert_eq!(
            token::Client::new(e, &destination).balance(&f.owner),
            owner_destination + receipt.destination_shares
        );

        totals.push((
            receipt.received,
            receipt.destination_shares,
            settlement_deposited,
            other_deposited,
            other_converted,
            settlement_refund,
            other_refund,
        ));
    }
    // Ordering the intermediary first or last changes nothing.
    assert_eq!(totals[0], totals[1]);
}
