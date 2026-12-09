// Replay of the Polygon book (SCF #45 T2 deliverable B): every money step of the Mother Theresa union on the Polygon
// GenericFundCore, up to the nila.land audit snapshot (block 91,130,864, 30 Jul 2026), sent in order and at its own
// ledger time through this fund_core, then the union's figures read back and printed next to Polygon's.
// The tape is built by scripts/replay/fetch_tape.mjs; amounts there are already in stroops (18 → 7 decimals, cut).
//
//   cargo test -p nila-fund-core replay_polygon -- --nocapture
//
// Two runs, both on the unchanged contract:
//   A  "as built": senior money goes into the senior pool and junior into the junior pool, as the tag routes them;
//      fees are the union config's treasury/rainy bp of the interest (R42); an expired escrow is `cover_expired_escrow`.
//   B  "control": one pool (senior deposits made into the junior pool, so the cash part has the same money behind
//      it as on Polygon), and the fee bp set before each repayment to Polygon's rule (fee = interest × 177 / loan
//      rate, split 100 : 77), and an expired escrow as a treasury withdrawal (on Polygon that burn is final). B checks
//      the loan arithmetic (interest, close, dust, principal refill) apart from the tranche design.
// In both, the loan rate is set per draw from the Polygon loan, capped at MAX_RATE_BP (12.5%, C14).

extern crate std;

use super::*;
use std::collections::HashMap;
use std::string::{String, ToString};
use std::vec::Vec as StdVec;
use std::{format, println};

const TAPE: &str = include_str!("../../../../scripts/replay/tape-2026-07-30.txt");

type TitleFn<'a> =
    dyn Fn(&mut HashMap<String, Address>, &mut HashMap<String, bool>, &str) -> Address + 'a;

#[derive(Clone, Copy, PartialEq)]
enum Run {
    AsBuilt,
    Control,
}

struct PendingLoan {
    borrower: String,
    amount: i128,
    rate_bp: u32,
}

#[derive(Default)]
struct Outcome {
    applied: u32,
    skipped: u32,
    refused: StdVec<String>,
    drawn: u32,
    closed: u32,
    // Polygon took a payment on a loan this fund_core had already closed (its early version kept loans open over
    // dust): the payer keeps it here, as Polygon kept it outside every pool.
    after_close: u32,
    // Unbonds cut to the free shares because the 18 → 7 decimal cut left a few stroops less here.
    clamped: u32,
}

struct Figures {
    junior_value: i128,
    senior_value: i128,
    borrows: i128,
    junior_cash: i128,
    senior_cash: i128,
    treasury: i128,
    rainy: i128,
    interest_paid: i128,
    open_loans: u32,
    // Expired cash the treasury paid for and not yet handed back to it (`cover_expired_escrow`, run A).
    expired_cash: i128,
}

fn ok<T, E: core::fmt::Debug, F: core::fmt::Debug>(
    r: Result<Result<T, E>, F>,
) -> Result<(), String> {
    match r {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(format!("{e:?}")),
        Err(e) => Err(format!("{e:?}")),
    }
}

fn hex32(env: &Env, h: &str) -> BytesN<32> {
    let h = h.trim_start_matches("0x");
    let mut b = [0u8; 32];
    for i in 0..32 {
        b[i] = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap();
    }
    BytesN::from_array(env, &b)
}

fn replay(run: Run) -> (Figures, Outcome, StdVec<i128>) {
    let fx = setup();
    fx.env.cost_estimate().budget().reset_unlimited();
    let c = fx.core();
    let base = union_cfg();
    let mut uc = UnionConfig {
        gate: 0, // Polygon had no member gate before a draw
        safety_bp: 0,
        safety_floor: 0,
        hard_stop: false,
        enforce_token_amount: false,
        ..base
    };
    c.set_union_config(&fx.union, &uc);

    let mut who: HashMap<String, Address> = HashMap::new();
    let mut titled: HashMap<String, bool> = HashMap::new();
    let mut pending: HashMap<String, PendingLoan> = HashMap::new();
    // Loans open here: Polygon loan id → its Polygon rate (bp).
    let mut drawn: HashMap<String, u32> = HashMap::new();
    let mut closed_here: HashMap<String, bool> = HashMap::new();
    // Every loan a draw was tried for (a refused one has no interest), for the interest total.
    let mut ever_drawn: StdVec<String> = StdVec::new();
    let mut out = Outcome::default();
    let mut snap: StdVec<i128> = StdVec::new();

    let addr = |who: &mut HashMap<String, Address>, k: &str| -> Address {
        who.entry(k.to_string())
            .or_insert_with(|| Address::generate(&fx.env))
            .clone()
    };
    let title =
        |who: &mut HashMap<String, Address>, titled: &mut HashMap<String, bool>, k: &str| {
            let a = addr(who, k);
            if !titled.contains_key(k) {
                fx.give_title(&a);
                titled.insert(k.to_string(), true);
            }
            a
        };
    let mint_fx = |amount: i128| {
        soroban_sdk::token::StellarAssetClient::new(&fx.env, &fx.nin).mint(&fx.fx_id, &amount);
    };

    for line in TAPE.lines() {
        let f: StdVec<&str> = line.split_whitespace().collect();
        if f.is_empty() {
            continue;
        }
        if f[0] == "#" {
            if f.get(1) == Some(&"snapshot") && f[2].parse::<u64>().is_ok() {
                snap = f[3..].iter().map(|x| x.parse::<i128>().unwrap()).collect();
            }
            continue;
        }
        let ts: u64 = f[0].parse().unwrap();
        if ts > fx.env.ledger().timestamp() {
            fx.at(ts);
        }
        let kind = f[1];
        let amt = |i: usize| f[i].parse::<i128>().unwrap();
        macro_rules! refuse {
            ($what:expr) => {
                out.refused.push(format!("{ts} {kind} {}", $what))
            };
        }
        // Senior positions are their own Soroban investor: on Polygon a wallet's junior and senior positions are
        // apart, and here a senior investor may hold no title.
        let senior_key = |a: &str| format!("S:{a}");
        match kind {
            "deposit_junior" => {
                let m = title(&mut who, &mut titled, f[2]);
                mint_fx(amt(3));
                match c.try_deposit_junior(&fx.union, &m, &amt(3)) {
                    Ok(Ok(())) => out.applied += 1,
                    e => refuse!(format!("{e:?}")),
                }
            }
            "deposit_senior" => {
                mint_fx(amt(3));
                let r = if run == Run::Control {
                    let m = title(&mut who, &mut titled, &senior_key(f[2]));
                    c.try_deposit_junior(&fx.union, &m, &amt(3))
                } else {
                    let s = addr(&mut who, &senior_key(f[2]));
                    c.try_deposit_senior(&fx.union, &s, &amt(3))
                };
                match r {
                    Ok(Ok(())) => out.applied += 1,
                    e => refuse!(format!("{e:?}")),
                }
            }
            "unbond_junior" | "unbond_senior" => {
                let senior_tr = kind == "unbond_senior";
                let k = if senior_tr {
                    senior_key(f[2])
                } else {
                    f[2].to_string()
                };
                let inv = addr(&mut who, &k);
                let junior_pool = !senior_tr || run == Run::Control;
                let m = if junior_pool {
                    c.get_junior_market(&fx.union)
                } else {
                    c.get_senior_market(&fx.union)
                };
                let mut shares = nila_math::to_shares(&fx.env, amt(3), m.index).unwrap();
                // The free shares (junior: invested less what her open loans lock, R27).
                let free = if junior_pool {
                    let pos = c.position(&fx.union, &inv);
                    nila_math::to_shares(&fx.env, pos.free, m.index).unwrap()
                } else {
                    let sp = c.senior_position(&fx.union, &inv);
                    sp.shares - sp.pending_shares - sp.claimable_shares
                };
                if shares > free
                    && nila_math::to_underlying(&fx.env, shares - free, m.index).unwrap() <= 100
                {
                    shares = free;
                    out.clamped += 1;
                }
                match c.try_request_unbond(&fx.union, &inv, &shares, &!junior_pool) {
                    Ok(Ok(())) => out.applied += 1,
                    e => refuse!(format!("{e:?}")),
                }
            }
            "claim_junior" | "claim_senior" => {
                let senior_tr = kind == "claim_senior";
                let k = if senior_tr {
                    senior_key(f[2])
                } else {
                    f[2].to_string()
                };
                let inv = addr(&mut who, &k);
                let r = if senior_tr && run == Run::AsBuilt {
                    ok(c.try_claim_senior(&fx.union, &inv, &0))
                } else {
                    ok(c.try_claim_junior_cash(&fx.union, &inv, &fx.leader, &0))
                };
                match r {
                    Ok(()) => out.applied += 1,
                    Err(e) => refuse!(e),
                }
            }
            "claim" => {
                let id = f[2].to_string();
                pending.insert(
                    id.clone(),
                    PendingLoan {
                        borrower: f[3].to_string(),
                        amount: amt(4),
                        rate_bp: f[5].parse().unwrap(),
                    },
                );
                if f[6] == "1" {
                    pending_draw(
                        &fx,
                        &c,
                        run,
                        &mut uc,
                        &mut who,
                        &mut titled,
                        &mut pending,
                        &mut drawn,
                        &mut out,
                        &id,
                        ts,
                        &title,
                    );
                    ever_drawn.push(id.clone());
                } else {
                    out.applied += 1; // created on Polygon, drawn at its accept
                }
            }
            "accept" => {
                let id = f[2].to_string();
                pending_draw(
                    &fx,
                    &c,
                    run,
                    &mut uc,
                    &mut who,
                    &mut titled,
                    &mut pending,
                    &mut drawn,
                    &mut out,
                    &id,
                    ts,
                    &title,
                );
                ever_drawn.push(id.clone());
            }
            "repay" => {
                let id = f[2].to_string();
                let Some(&rate) = drawn.get(&id) else {
                    if closed_here.contains_key(&id) {
                        out.after_close += 1;
                    } else {
                        refuse!(format!("{} not drawn here", &id[id.len() - 8..]));
                    }
                    continue;
                };
                if run == Run::Control {
                    // Polygon: fee = interest × 100 / rate, rainy = interest × 77 / rate (in bp of the interest).
                    uc.treasury_fee_bp = (100 * 10_000 + rate / 2) / rate;
                    uc.rainy_fee_bp = (77 * 10_000 + rate / 2) / rate;
                    c.set_union_config(&fx.union, &uc);
                }
                mint_fx(amt(3));
                match c.try_repay_loan(&fx.union, &hex32(&fx.env, &id), &amt(3)) {
                    Ok(Ok(closed)) => {
                        out.applied += 1;
                        if closed {
                            out.closed += 1;
                            drawn.remove(&id);
                            closed_here.insert(id.clone(), true);
                        }
                    }
                    e => refuse!(format!("{id} {e:?}")),
                }
            }
            "repaid_event" => out.skipped += 1, // Polygon's close marker; the repay line carries the money
            "remove" => {
                if pending.remove(f[2]).is_some() {
                    out.applied += 1;
                } else {
                    refuse!(format!("{} not pending", f[2]));
                }
            }
            "treasury_deposit" => {
                mint_fx(amt(2));
                match c.try_deposit_union_treasury(&fx.union, &amt(2)) {
                    Ok(Ok(())) => out.applied += 1,
                    e => refuse!(format!("{e:?}")),
                }
            }
            "treasury_withdraw" => {
                match c.try_withdraw_union_treasury(&fx.leader, &fx.union, &amt(2), &false) {
                    Ok(Ok(())) => out.applied += 1,
                    e => refuse!(format!("{e:?}")),
                }
            }
            "treasury_burn" => {
                let r = if run == Run::AsBuilt {
                    ok(c.try_cover_expired_escrow(&fx.union, &amt(2)))
                } else {
                    ok(c.try_withdraw_union_treasury(&fx.leader, &fx.union, &amt(2), &false))
                };
                match r {
                    Ok(()) => out.applied += 1,
                    Err(e) => refuse!(e),
                }
            }
            // A 0.0131 nIN yield payout of an early Core version: no Soroban counterpart.
            "yield_claimed" => out.skipped += 1,
            other => panic!("unknown tape step {other}"),
        }
    }
    fx.assert_conserved();

    let jm = c.get_junior_market(&fx.union);
    let sm = c.get_senior_market(&fx.union);
    let book = c.union_book(&fx.union);
    let fig = Figures {
        junior_value: nila_math::to_underlying(&fx.env, jm.total_shares, jm.index).unwrap(),
        senior_value: nila_math::to_underlying(&fx.env, sm.total_shares, sm.index).unwrap(),
        borrows: book.borrows,
        junior_cash: jm.cash,
        senior_cash: sm.cash,
        treasury: book.treasury,
        rainy: book.rainy,
        interest_paid: ever_drawn
            .iter()
            .filter_map(|id| c.food_token(&fx.union, &hex32(&fx.env, id)))
            .map(|t| t.loan.interest_paid)
            .sum(),
        open_loans: drawn.len() as u32,
        expired_cash: fx.env.as_contract(&fx.core_id, || {
            fx.env
                .storage()
                .persistent()
                .get::<_, i128>(&DataKey::ExpiredCash(fx.union.clone()))
                .unwrap_or(0)
        }),
    };
    (fig, out, snap)
}

#[allow(clippy::too_many_arguments)]
fn pending_draw(
    fx: &Fx,
    c: &FundCoreClient,
    _run: Run,
    uc: &mut UnionConfig,
    who: &mut HashMap<String, Address>,
    titled: &mut HashMap<String, bool>,
    pending: &mut HashMap<String, PendingLoan>,
    drawn: &mut HashMap<String, u32>,
    out: &mut Outcome,
    id: &str,
    ts: u64,
    title: &TitleFn,
) {
    let Some(p) = pending.remove(id) else {
        out.refused.push(format!("{ts} draw {id} never claimed"));
        return;
    };
    let m = title(who, titled, &p.borrower);
    uc.rate_bp = core::cmp::min(p.rate_bp, MAX_RATE_BP);
    c.set_union_config(&fx.union, uc);
    let tid = hex32(&fx.env, id);
    c.attest_food_token(&fx.attester, &fx.union, &tid, &m, &p.amount, &0);
    match c.try_draw_loan(&fx.union, &m, &tid, &p.amount, &0) {
        Ok(Ok(())) => {
            out.applied += 1;
            out.drawn += 1;
            drawn.insert(id.to_string(), p.rate_bp);
        }
        e => out.refused.push(format!(
            "{ts} draw {} {:.2} nIN: {e:?} (junior cash {:.2})",
            &id[id.len() - 8..],
            p.amount as f64 / 1e7,
            c.get_junior_market(&fx.union).cash as f64 / 1e7
        )),
    }
}

fn nin_str(v: i128) -> String {
    let neg = v < 0;
    let v = v.abs();
    let whole = v / NIN;
    let frac = (v % NIN) / 1000; // 4 decimals
    let mut w = whole.to_string();
    let mut i = w.len() as isize - 3;
    while i > 0 {
        w.insert(i as usize, ',');
        i -= 3;
    }
    format!("{}{}.{:04}", if neg { "-" } else { "" }, w, frac)
}

#[test]
fn replay_polygon_2026_07_30() {
    let mut rows: StdVec<(&str, i128, i128, i128)> = StdVec::new();
    let (a, oa, snap) = replay(Run::AsBuilt);
    let (b, ob, _) = replay(Run::Control);
    // snapshot: junior deposits, senior deposits, outstanding, junior cash, senior cash, treasury, rainy
    let p = |i: usize| snap[i];
    rows.push(("Junior tranche value", p(0), a.junior_value, b.junior_value));
    rows.push(("Senior tranche value", p(1), a.senior_value, b.senior_value));
    rows.push((
        "Junior + senior value",
        p(0) + p(1),
        a.junior_value + a.senior_value,
        b.junior_value + b.senior_value,
    ));
    rows.push(("Outstanding principal", p(2), a.borrows, b.borrows));
    rows.push(("Idle cash, junior", p(3), a.junior_cash, b.junior_cash));
    rows.push(("Idle cash, senior", p(4), a.senior_cash, b.senior_cash));
    rows.push((
        "Idle cash, total",
        p(3) + p(4),
        a.junior_cash + a.senior_cash,
        b.junior_cash + b.senior_cash,
    ));
    rows.push(("Treasury", p(5), a.treasury, b.treasury));
    rows.push(("Rainy-day reserve", p(6), a.rainy, b.rainy));
    println!("| Metric (nIN) | Polygon | Soroban A | A − Polygon | Soroban B | B − Polygon |");
    println!("|---|---:|---:|---:|---:|---:|");
    for (n, pv, av, bv) in &rows {
        println!(
            "| {n} | {} | {} | {} | {} | {} |",
            nin_str(*pv),
            nin_str(*av),
            nin_str(av - pv),
            nin_str(*bv),
            nin_str(bv - pv)
        );
    }
    rows.push((
        "Interest collected, all loans",
        p(7),
        a.interest_paid,
        b.interest_paid,
    ));
    for (n, pv, av, bv) in &rows[rows.len() - 1..] {
        println!(
            "| {n} | {} | {} | {} | {} | {} |",
            nin_str(*pv),
            nin_str(*av),
            nin_str(av - pv),
            nin_str(*bv),
            nin_str(bv - pv)
        );
    }
    println!(
        "| Open loans (count) | {} | {} | {} | {} | {} |",
        p(8),
        a.open_loans,
        a.open_loans as i128 - p(8),
        b.open_loans,
        b.open_loans as i128 - p(8)
    );
    println!(
        "expired cash still booked (cover_expired_escrow, not yet handed back to the treasury): A {}, B {}",
        nin_str(a.expired_cash),
        nin_str(b.expired_cash)
    );
    for (name, o) in [("A", &oa), ("B", &ob)] {
        println!(
            "run {name}: applied {}, skipped {}, paid after close {}, unbonds cut by rounding {}, refused {}, drawn {}, closed {}",
            o.applied,
            o.skipped,
            o.after_close,
            o.clamped,
            o.refused.len(),
            o.drawn,
            o.closed
        );
        for r in &o.refused {
            println!("  refused {r}");
        }
    }
    // The control run is the arithmetic check: every step goes through, and the loan book lands on Polygon's
    // within the dust Polygon keeps on closed loans (its unionBorrowsAgg is not cut by the last 0.1 nIN).
    // What the control run refuses, and why (see nila-scf45 tranche-2/polygon-replay-2026-07-30.md):
    // - two December 2025 claims made minutes after their request (Polygon's unbonding was 2 minutes then; here 14
    //   days, R28); a later claim of the same investor collects them;
    // - the 8 Jun 2026 draw of 23,822.98 nIN (loan …00072860): the pool is short, because the 12.5% cap (C14) earned
    //   618 nIN less interest on three loans Polygon priced at 15.8–19.2%, and a pending unbond is held back here.
    assert_eq!(ob.refused.len(), 3);
    assert!(ob.refused[..2]
        .iter()
        .all(|r| r.contains("NotEligibleMaturity")));
    assert!(ob.refused[2].contains("draw 00072860"));
    // Without that draw the book lands on Polygon's within Polygon's own dust (unionBorrowsAgg keeps the last
    // fraction of closed loans; here it is written off at the close).
    assert!((b.borrows + 238_229_771_490 - p(2)).abs() < NIN);
}
