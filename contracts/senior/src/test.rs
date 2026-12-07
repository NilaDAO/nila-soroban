#![cfg(test)]
//! The guarantee pool (executive decision 23 Nov): deposits, the fee raising the index, a loss cover lowering
//! it, exits after 14 days within the daily cap. fx_pool, fund_core, roles and the LP's account are stand-ins
//! here; the fee runs end to end against the real contracts in `fund-core/src/test.rs`.

extern crate std;

use super::*;
use soroban_sdk::{
    contract, contractimpl,
    testutils::{Address as _, Ledger},
    token::StellarAssetClient,
    Env,
};

const ONE: i128 = 10_000_000;
const T0: u64 = 1_700_000_000;

#[contract]
struct MockFx;
#[contractimpl]
impl MockFx {
    pub fn rate(env: Env) -> Option<Fix> {
        Some(Fix {
            inr_per_usd: 90 * ONE,
            valid_until: env.ledger().timestamp() + 600,
            set_by: env.current_contract_address(),
        })
    }
    /// A Collect's confirm: the LP's USDC for senior's part has arrived (the test sends it), then fee_in.
    pub fn collect_fee(env: Env, union: Address, inr: i128, usdc: i128) {
        let senior: Address = env.storage().instance().get(&1u32).unwrap();
        SeniorContractClient::new(&env, &senior).fee_in(&union, &inr, &usdc);
    }
    /// fx_pool pulls the cover's USDC from senior (it then pays nIN into fund_core; not modelled here).
    pub fn cover_from_senior(env: Env, _union: Address, usdc: i128) -> i128 {
        let t: Address = env.storage().instance().get(&0u32).unwrap();
        let senior: Address = env.storage().instance().get(&1u32).unwrap();
        TokenClient::new(&env, &t).transfer(&senior, env.current_contract_address(), &usdc);
        usdc * 90
    }
    pub fn wire(env: Env, usdc: Address, senior: Address) {
        env.storage().instance().set(&0u32, &usdc);
        env.storage().instance().set(&1u32, &senior);
    }
}

/// roles: the unions the trust admitted (`admit`), as `roles.is_union`.
#[contract]
struct MockRoles;
#[contractimpl]
impl MockRoles {
    pub fn admit(env: Env, union: Address) {
        env.storage().instance().set(&union, &true);
    }
    pub fn is_union(env: Env, union: Address) -> bool {
        env.storage().instance().get(&union).unwrap_or(false)
    }
}

/// fund_core: a voucher loss of ₹9,990 (111 USDC at ₹90) booked.
#[contract]
struct MockCore;
#[contractimpl]
impl MockCore {
    pub fn voucher_loss(_env: Env, _union: Address) -> i128 {
        9_990 * ONE
    }
}

struct S {
    env: Env,
    s: SeniorContractClient<'static>,
    usdc: Address,
    fx: Address,
    roles: Address,
}

fn setup() -> S {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(T0);
    let admin = Address::generate(&env);
    let usdc = env
        .register_stellar_asset_contract_v2(admin.clone())
        .address();
    let fx = env.register(MockFx, ());
    let core = env.register(MockCore, ());
    let roles = env.register(MockRoles, ());
    let id = env.register(
        SeniorContract,
        (admin, usdc.clone(), core, fx.clone(), roles.clone()),
    );
    MockFxClient::new(&env, &fx).wire(&usdc, &id);
    S {
        env: env.clone(),
        s: SeniorContractClient::new(&env, &id),
        usdc,
        fx,
        roles,
    }
}

impl S {
    fn investor(&self, usdc: i128) -> Address {
        let who = Address::generate(&self.env);
        self.s.set_investor(
            &who,
            &true,
            &BytesN::from_array(&self.env, &[2; 32]),
            &Tag::Offshore,
        );
        StellarAssetClient::new(&self.env, &self.usdc).mint(&who, &usdc);
        who
    }
    fn admit(&self) -> Address {
        let u = Address::generate(&self.env);
        MockRolesClient::new(&self.env, &self.roles).admit(&u);
        u
    }
    fn split(&self, ps: &[(&Address, u32)]) -> Vec<Part> {
        let mut v = Vec::new(&self.env);
        for (u, bp) in ps {
            v.push_back(Part {
                union: (*u).clone(),
                bp: *bp,
            });
        }
        v
    }
    fn bal(&self, who: &Address) -> i128 {
        TokenClient::new(&self.env, &self.usdc).balance(who)
    }
}

#[test]
fn deposits_wait_for_the_cap_and_residency_is_set_once() {
    let t = setup();
    let s = &t.s;
    let a = t.investor(1_000 * ONE);
    let kyc = BytesN::from_array(&t.env, &[2; 32]);
    assert_eq!(s.try_deposit(&a, &(10 * ONE)), Err(Ok(Error::AboveCap)));
    assert_eq!(
        s.try_set_investor(&a, &true, &kyc, &Tag::Domestic),
        Err(Ok(Error::TagFixed))
    );
    let b = Address::generate(&t.env);
    assert_eq!(s.try_deposit(&b, &ONE), Err(Ok(Error::NotAccepted)));
    s.set_cap(&(1_000 * ONE));
    assert_eq!(s.deposit(&a, &(400 * ONE)), 400 * ONE);
    assert_eq!(s.total(), 400 * ONE);
    assert_eq!(t.bal(&s.address), 400 * ONE);
    s.set_paused(&true);
    assert_eq!(s.try_deposit(&a, &ONE), Err(Ok(Error::Paused)));
}

/// The fee raises the index for every share; a later deposit buys fewer shares; a cover lowers it.
#[test]
fn the_fee_raises_the_index_and_a_cover_lowers_it() {
    let t = setup();
    let s = &t.s;
    s.set_cap(&(10_000 * ONE));
    let a = t.investor(1_000 * ONE);
    s.deposit(&a, &(1_000 * ONE));
    let union = Address::generate(&t.env);
    // Only fx_pool brings a fee (at a Collect's confirm): 10 USDC for ₹900.
    t.env.set_auths(&[]);
    assert!(s.try_fee_in(&union, &(900 * ONE), &(10 * ONE)).is_err());
    t.env.mock_all_auths();
    StellarAssetClient::new(&t.env, &t.usdc).mint(&s.address, &(10 * ONE));
    MockFxClient::new(&t.env, &t.fx).collect_fee(&union, &(900 * ONE), &(10 * ONE));
    assert_eq!(s.total(), 1_010 * ONE);
    // Shares are valued rounded down, a stroop at most, in the pool's favour.
    assert!(1_010 * ONE - s.holding(&a).1 <= 1);
    assert_eq!(t.bal(&s.address), 1_010 * ONE);
    // A new investor buys at the new index: her 101 USDC is worth 101 USDC, not more.
    let b = t.investor(101 * ONE);
    s.deposit(&b, &(101 * ONE));
    assert!(101 * ONE - s.holding(&b).1 <= 2);
    // A cover of the union's booked voucher loss (₹9,990 = 111 USDC at ₹90): proposed with a ceiling, refused
    // before 48 hours, then paid to the union through fx_pool; every share falls pro rata.
    assert_eq!(
        s.try_propose_cover(&union, &(2_000 * ONE)),
        Err(Ok(Error::NoCover))
    );
    s.propose_cover(&union, &(500 * ONE));
    assert_eq!(s.try_execute_cover(), Err(Ok(Error::NotReady)));
    t.env.ledger().set_timestamp(T0 + COVER_DELAY);
    assert_eq!(s.execute_cover(), 111 * ONE);
    assert_eq!(t.bal(&t.fx), 111 * ONE);
    assert_eq!(s.total(), 1_000 * ONE);
    // 111 of 1,111 USDC paid out: every share keeps 1,000 / 1,111 of its value.
    assert!((s.holding(&a).1 - 1_010 * ONE * 1_000 / 1_111).abs() <= 3);
    assert!((s.holding(&b).1 - 101 * ONE * 1_000 / 1_111).abs() <= 3);
    assert_eq!(s.pending_cover(), None);
    // Cancel works the same way, and nothing moves.
    s.propose_cover(&union, &ONE);
    s.cancel_cover();
    assert_eq!(s.total(), 1_000 * ONE);
}

/// An exit waits 14 days, is paid at the index of then (a cover during the wait counts) and within the daily cap.
#[test]
fn exits_wait_14_days_and_stay_within_the_daily_cap() {
    let t = setup();
    let s = &t.s;
    s.set_cap(&(10_000 * ONE));
    s.set_daily_cap(&(500 * ONE));
    let a = t.investor(1_000 * ONE);
    let shares = s.deposit(&a, &(1_000 * ONE));
    assert_eq!(
        s.try_request_redeem(&a, &(shares + 1)),
        Err(Ok(Error::AboveShares))
    );
    s.request_redeem(&a, &(shares / 2));
    assert_eq!(s.try_redeem(&a), Err(Ok(Error::NotReady)));
    // A cover in the meantime hits the pending shares too.
    s.propose_cover(&a, &(100 * ONE));
    t.env.ledger().set_timestamp(T0 + COVER_DELAY);
    s.execute_cover();
    t.env.ledger().set_timestamp(T0 + UNBOND);
    assert_eq!(s.redeem(&a), 450 * ONE);
    assert_eq!(t.bal(&a), 450 * ONE);
    assert_eq!(s.paid_today(), 450 * ONE);
    // The rest the same day passes the cap: it waits for the next day.
    s.request_redeem(&a, &s.holding(&a).0.shares);
    t.env.ledger().set_timestamp(T0 + 2 * UNBOND);
    assert_eq!(s.redeem(&a), 450 * ONE);
    assert_eq!(s.total(), 0);
    assert_eq!(s.total_shares(), 0);
    assert_eq!(s.holding(&a).0, Holding::default());
    assert_eq!(s.daily_cap(), 500 * ONE);
    assert_eq!(s.try_set_daily_cap(&-1), Err(Ok(Error::AmountZero)));
}

#[test]
fn the_daily_cap_counts_per_utc_day() {
    let t = setup();
    let s = &t.s;
    s.set_cap(&(10_000 * ONE));
    s.set_daily_cap(&(100 * ONE));
    let a = t.investor(300 * ONE);
    let sh = s.deposit(&a, &(300 * ONE));
    s.request_redeem(&a, &(sh / 3 * 2));
    t.env.ledger().set_timestamp(T0 + UNBOND);
    assert_eq!(s.try_redeem(&a), Err(Ok(Error::AboveDailyCap)));
    assert_eq!(s.daily_cap(), 100 * ONE);
}

#[test]
fn only_the_trust_sets_caps_investors_covers_and_upgrades() {
    let t = setup();
    let s = &t.s;
    let kyc = BytesN::from_array(&t.env, &[1; 32]);
    let x = Address::generate(&t.env);
    t.env.set_auths(&[]);
    assert!(s.try_set_cap(&1).is_err());
    assert!(s.try_set_daily_cap(&1).is_err());
    assert!(s.try_set_investor(&x, &true, &kyc, &Tag::Offshore).is_err());
    assert!(s.try_set_paused(&true).is_err());
    assert!(s.try_propose_cover(&x, &1).is_err());
    assert!(s.try_cancel_cover().is_err());
    assert!(s.try_upgrade(&kyc).is_err());
    assert_eq!(s.upgrade_delay(), UPGRADE_DELAY);
    assert_eq!(s.daily_cap(), DEFAULT_DAILY_CAP);
    assert_eq!(s.index(), nila_math::RAY);
}

/// The union split steers only (7 Dec): one share price for all; the split decides each union's guarantee and caps
/// its cover; fees and covers are counted per union.
#[test]
fn the_split_steers_the_guarantee_not_the_value() {
    let t = setup();
    let s = &t.s;
    s.set_cap(&(10_000 * ONE));
    let (m, k) = (t.admit(), t.admit());
    let a = t.investor(1_000 * ONE);
    let b = t.investor(1_000 * ONE);
    // Bad splits: not adding up, a stranger, a union twice.
    assert_eq!(
        s.try_set_split(&a, &t.split(&[(&m, 1_000)])),
        Err(Ok(Error::BadSplit))
    );
    let x = Address::generate(&t.env);
    assert_eq!(
        s.try_set_split(&a, &t.split(&[(&x, 10_000)])),
        Err(Ok(Error::BadSplit))
    );
    assert_eq!(
        s.try_set_split(&a, &t.split(&[(&m, 5_000), (&m, 5_000)])),
        Err(Ok(Error::BadSplit))
    );
    // a: 10% m, 90% k, set before the deposit; b: the index.
    s.set_split(&a, &t.split(&[(&m, 1_000), (&k, 9_000)]));
    s.deposit(&a, &(1_000 * ONE));
    s.deposit(&b, &(1_000 * ONE));
    assert_eq!(s.guarantee(&m).usdc, 100 * ONE);
    assert_eq!(s.guarantee(&k).usdc, 900 * ONE);
    assert_eq!(s.index_part(), 1_000 * ONE);
    // A fee from m raises every share alike; it is counted for m.
    StellarAssetClient::new(&t.env, &t.usdc).mint(&s.address, &(20 * ONE));
    MockFxClient::new(&t.env, &t.fx).collect_fee(&m, &(1_800 * ONE), &(20 * ONE));
    assert_eq!(s.holding(&a).1, s.holding(&b).1);
    assert_eq!(s.guarantee(&m).fees, 20 * ONE);
    assert!((s.guarantee(&k).usdc - 909 * ONE).abs() <= 1);
    // A cover for m is capped at m's guarantee plus the index part; it lowers every share alike.
    assert_eq!(
        s.try_propose_cover(&m, &(1_200 * ONE)),
        Err(Ok(Error::NoCover))
    );
    s.propose_cover(&m, &(200 * ONE));
    t.env.ledger().set_timestamp(T0 + COVER_DELAY);
    assert_eq!(s.execute_cover(), 111 * ONE);
    assert_eq!(s.guarantee(&m).covered, 111 * ONE);
    assert_eq!(s.holding(&a).1, s.holding(&b).1);
    // a moves to the index: her shares leave m and k at once.
    s.set_split(&a, &Vec::new(&t.env));
    assert_eq!((s.guarantee(&m).usdc, s.guarantee(&k).usdc), (0, 0));
    assert_eq!(s.index_part(), s.total());
    // b points all at k, then exits: k's guarantee goes with her shares when they are paid.
    s.set_split(&b, &t.split(&[(&k, 10_000)]));
    let sh = s.holding(&b).0.shares;
    s.request_redeem(&b, &sh);
    assert!(s.guarantee(&k).usdc > 0);
    t.env.ledger().set_timestamp(T0 + COVER_DELAY + UNBOND);
    s.redeem(&b);
    assert_eq!(s.guarantee(&k).usdc, 0);
    assert_eq!(s.split(&b), t.split(&[(&k, 10_000)]));
}

#[test]
fn storage_layout_is_frozen() {
    use soroban_sdk::{xdr::ToXdr, IntoVal, Val};
    let env = Env::default();
    let a = Address::from_str(
        &env,
        "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
    );
    let h = BytesN::from_array(&env, &[7; 32]);
    let mut v: soroban_sdk::Vec<Val> = soroban_sdk::Vec::new(&env);
    for k in [
        DataKey::Admin,
        DataKey::Usdc,
        DataKey::FundCore,
        DataKey::FxPool,
        DataKey::Roles,
        DataKey::Paused,
        DataKey::Cap,
        DataKey::Total,
        DataKey::Investor(a.clone()),
        DataKey::DailyCap,
        DataKey::DayOut(1),
        DataKey::Index,
        DataKey::TotalShares,
        DataKey::Holding(a.clone()),
        DataKey::PendingCover,
        DataKey::Split(a.clone()),
        DataKey::Weight(a.clone()),
        DataKey::IndexWeight,
        DataKey::Fees(a.clone()),
        DataKey::Covered(a.clone()),
    ] {
        v.push_back(k.into_val(&env));
    }
    v.push_back(
        Investor {
            accepted: true,
            kyc_ref: h.clone(),
            tag: Tag::Domestic,
        }
        .into_val(&env),
    );
    v.push_back(
        Holding {
            shares: 1,
            pending: 2,
            request_ts: 3,
        }
        .into_val(&env),
    );
    v.push_back(
        Cover {
            union: a.clone(),
            usdc: 4,
            eta: 5,
        }
        .into_val(&env),
    );
    v.push_back(
        Part {
            union: a.clone(),
            bp: 6,
        }
        .into_val(&env),
    );
    v.push_back(
        UnionGuarantee {
            usdc: 7,
            fees: 8,
            covered: 9,
        }
        .into_val(&env),
    );
    let got: BytesN<32> = env.crypto().sha256(&v.to_xdr(&env)).into();
    let hex: std::string::String = got
        .to_array()
        .iter()
        .map(|b| std::format!("{b:02x}"))
        .collect();
    assert_eq!(
        hex, "31feb60ed79d622ef98e17f248e69f2c475aaab32ae6df8138549e5b2e616010",
        "senior storage layout changed"
    );
}
