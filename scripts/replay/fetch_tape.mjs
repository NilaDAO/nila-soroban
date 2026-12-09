#!/usr/bin/env node
// Polygon → event tape for the fund_core replay (SCF #45 T2 deliverable B). Read-only: no keys, no transactions.
//
//   POLYGON_ARCHIVE_RPC=<archive RPC that serves eth_getLogs over the whole range> node fetch_tape.mjs
//
// What it reads, all on Polygon mainnet up to the snapshot block (default 91,130,864, 30 Jul 2026):
//   1. every GenericFundCore log;
//   2. every nIN Transfer into or out of the Core, for both nIN tokens the Core has used (NilaNIN, then NilaNINV2),
//      so repayments and treasury moves that emit no Core event are still seen;
//   3. each of those transactions (input, sender) and its receipt, to tie a money move to its call;
//   4. the union's state at the snapshot block by eth_call (an archive state RPC: POLYGON_STATE_RPC, default drpc).
// It writes tape-<date>.json (every step with its tx hash, block and time, plus the snapshot) and tape-<date>.txt
// (one line per step, what the Rust replay test reads). Raw RPC answers are cached in CACHE_DIR (default .cache/).
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { ethers } from "ethers";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const LOGS_RPC = process.env.POLYGON_ARCHIVE_RPC;
const STATE_RPC = process.env.POLYGON_STATE_RPC || "https://polygon.drpc.org";
const CACHE = process.env.CACHE_DIR || path.join(HERE, ".cache");
const FROM = Number(process.env.FROM_BLOCK || 79_656_146); // first Nila deploy on Polygon (Dec 2025)
const TO = Number(process.env.SNAPSHOT_BLOCK || 91_130_864); // nila.land/audit snapshot, 2026-07-30T08:48:36Z
const OUT = process.env.OUT || "2026-07-30";

const UNION = "0xf18e4966731bd6d3a56c1eb23da7c708c9c48070"; // Mother Theresa
const CORE = "0x4173bbaf66a4f9a2705d05b800e8602370366756";
const VIEWER = "0x435a12c4fd4b5a2d1d2ae6ab19d431d62084adda";
const FXPOOL = "0xbae307fe0a453955c649cd8f81e3da572df448ea";
const NIN_TOKENS = ["0xd1f49598e42d30cd900ea86244485ca0647d31c7", "0x3221749c0c37958375ee92332e5ba7d73ec45865"];
const ZERO = "0x0000000000000000000000000000000000000000";
const TRANSFER = ethers.id("Transfer(address,address,uint256)");

if (!LOGS_RPC) {
  console.error("Set POLYGON_ARCHIVE_RPC to an archive RPC that serves eth_getLogs over a wide block range.");
  process.exit(1);
}
fs.mkdirSync(CACHE, { recursive: true });

// ---------- RPC with a file cache ----------
async function rpc(url, method, params) {
  for (let i = 0; i < 6; i++) {
    try {
      const r = await fetch(url, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
      });
      const j = await r.json();
      if (j.error) throw new Error(`${method}: ${JSON.stringify(j.error)}`);
      return j.result;
    } catch (e) {
      if (i === 5) throw e;
      await new Promise((s) => setTimeout(s, 1500 * (i + 1)));
    }
  }
}
async function cached(name, f) {
  const p = path.join(CACHE, name.replace(/[^a-zA-Z0-9_.-]/g, "_") + ".json");
  if (fs.existsSync(p)) return JSON.parse(fs.readFileSync(p, "utf8"));
  const v = await f();
  fs.writeFileSync(p, JSON.stringify(v));
  return v;
}
async function getLogs(filter, a = FROM, b = TO) {
  try {
    return await rpc(LOGS_RPC, "eth_getLogs", [{ ...filter, fromBlock: ethers.toQuantity(a), toBlock: ethers.toQuantity(b) }]);
  } catch (e) {
    if (b <= a) throw e;
    const m = Math.floor((a + b) / 2); // too wide or too many logs: halve
    return [...(await getLogs(filter, a, m)), ...(await getLogs(filter, m + 1, b))];
  }
}

// ---------- ABIs: the deployed Core's events and calls, plus the two older LoanClaimed layouts ----------
const coreIface = new ethers.Interface([
  "event Deposit(address indexed investor, uint8 tranche, address indexed unionAddr, bytes32 loanType, uint256 amount, uint256 sharesOut)",
  "event UnbondRequested(address indexed investor, uint8 tranche, address indexed unionAddr, bytes32 loanType, uint256 shares, uint256 principalSnap)",
  "event UnbondPromoted(address indexed investor, uint8 tranche, address indexed unionAddr, bytes32 loanType, uint256 shares, uint256 principalSnap)",
  "event Claimed(address indexed investor, uint8 tranche, address indexed unionAddr, bytes32 loanType, uint256 amount)",
  "event YieldClaimed(address indexed investor, uint8 tranche, address indexed unionAddr, bytes32 loanType, uint256 amount)",
  "event LoanClaimed(address indexed unionAddr, bytes32 indexed loanId, address borrower, bytes32 loanType, uint256 amount, uint16 rateBP, uint40 sosDate, uint40 drawdownTs, bool fastDraw)",
  "event LoanAccepted(address indexed unionAddr, bytes32 indexed loanId, uint256 amount, address borrower)",
  "event LoanRepaid(address indexed unionAddr, bytes32 indexed loanId, uint256 interestPaid, uint256 principalPaid)",
  "event LoanDefaulted(address indexed unionAddr, bytes32 indexed loanId, uint256 juniorApplied, uint256 seniorApplied)",
  "event LoanRemoved(address indexed unionAddr, bytes32 indexed loanId, address borrower)",
  "event TreasuryBurnedForExpiry(address indexed unionAddr, uint256 burned, uint256 requested)",
  "function repayLoan(address unionAddr, bytes32 loanId, uint256 amount)",
  "function withdrawUnionTreasury(address unionAddr, uint256 amount, bool fromRainy, bool deposit)",
  "function depositJunior(address unionAddr, bytes32 loanType, uint256 amount, address member)",
  "function depositSenior(address unionAddr, uint256 amount)",
  "function AcceptLoan(address unionAddr, bytes32 loanId, uint256 escrowId)",
  "function getJuniorMarket(address unionAddr, bytes32 loanType) view returns (uint256 cash, uint256 index, uint256 totalShares, uint256 totalBorrows, uint256 claimablePrincipal)",
  "function getSeniorMarket(address unionAddr) view returns (uint256 cash, uint256 index, uint256 totalShares, uint256 totalBorrows, uint256 claimablePrincipal)",
  "function unionBorrowsAgg(address) view returns (uint256)",
  "function unionTreasury(address) view returns (uint256)",
  "function unionRainyDay(address) view returns (uint256)",
  "function unionClaimable(address) view returns (uint256)",
  "function treasuryFeeBP() view returns (uint16)",
  "function loans(address, bytes32) view returns (address borrower, bytes32 loanType, uint128 principal, uint16 rateBP, uint40 createTs, uint40 drawdownTs, uint40 maturityTs, uint128 principalPaid, uint128 interestPaid, uint128 fundedFromJunior, uint128 fundedFromSenior, bool defaulted, bool liquidated, uint16 milestone, bytes32 milestoneDigest, uint40 digestTs, uint40 lastAccrualTs, uint128 interestAccrued, bool lowerRate, uint40 sosDate)",
  "function rainyFeeBP() view returns (uint16)",
]);
// Older LoanClaimed layouts (borrower, loanType, amount, rateBP, ts[, fastDraw]), seen in the log as raw topics.
const LC_V0 = "0x72dfb96e79e0a5eece2c28cdb883e13895c29e7182f0d66acd6455e2267d0416";
const LC_V1 = "0xd5d311dd2d10fd0b7e6168892e2254f5262a5dad9b6d892e685e06d13196acf3";
const fxIface = new ethers.Interface([
  "function cashScanMint(address unionAddr, bytes32 loanType, uint256 inrValue, bytes32 scanHash, uint8 purpose, bytes32 loanId, address member, uint256 escrowIdToResolve)",
  "event CashScanMint(uint256 indexed escrowId, address indexed union, address indexed fundAddr, uint256 ninAmount, uint256 inrValue, uint256 rate, uint64 deadline, bytes32 scanHash)",
]);
const viewerIface = new ethers.Interface([
  "function getFundTotalsByTranche(uint8 tranche, address unionAddr, bytes32 loanType) view returns (uint256 totalDeposits, uint256 totalBorrows, uint256 index)",
]);

const topicAddr = (t) => ("0x" + t.slice(26)).toLowerCase();
const hasUnion = (l) => l.topics.slice(1).some((t) => topicAddr(t) === UNION);

async function main() {
  // 1–2. logs
  const coreLogs = await cached(`core_logs_${FROM}_${TO}`, () => getLogs({ address: CORE }));
  const ninIn = await cached(`nin_in_${FROM}_${TO}`, () => getLogs({ address: NIN_TOKENS, topics: [TRANSFER, null, ethers.zeroPadValue(CORE, 32)] }));
  const ninOut = await cached(`nin_out_${FROM}_${TO}`, () => getLogs({ address: NIN_TOKENS, topics: [TRANSFER, ethers.zeroPadValue(CORE, 32)] }));
  console.log(`core logs ${coreLogs.length}, nIN in ${ninIn.length}, nIN out ${ninOut.length}`);

  // 3. the transactions: any Core log naming the union, any nIN move of the Core
  const hashes = new Set([...coreLogs.filter(hasUnion), ...ninIn, ...ninOut].map((l) => l.transactionHash));
  const txs = {};
  let n = 0;
  for (const h of hashes) {
    const tx = await cached(`tx_${h}`, () => rpc(STATE_RPC, "eth_getTransactionByHash", [h]));
    const rc = await cached(`rc_${h}`, () => rpc(STATE_RPC, "eth_getTransactionReceipt", [h]));
    txs[h] = { tx, rc };
    if (++n % 50 === 0) console.log(`tx ${n}/${hashes.size}`);
  }
  const blockTs = {};
  for (const { rc } of Object.values(txs)) {
    for (const l of rc.logs) if (l.blockTimestamp) blockTs[Number(l.blockNumber)] = Number(l.blockTimestamp);
  }
  for (const l of [...coreLogs, ...ninIn, ...ninOut]) if (l.blockTimestamp) blockTs[Number(l.blockNumber)] = Number(l.blockTimestamp);
  for (const { rc } of Object.values(txs)) {
    const b = Number(rc.blockNumber);
    if (!blockTs[b]) {
      const blk = await cached(`blk_${b}`, () => rpc(STATE_RPC, "eth_getBlockByNumber", [ethers.toQuantity(b), false]));
      blockTs[b] = Number(blk.timestamp);
    }
  }

  // 4. classify each transaction into replay steps, in chain order
  const ordered = Object.values(txs).sort((a, b) => Number(a.rc.blockNumber) - Number(b.rc.blockNumber) || Number(a.rc.transactionIndex) - Number(b.rc.transactionIndex));
  const steps = [];
  const unknown = [];
  for (const { tx, rc } of ordered) {
    const block = Number(rc.blockNumber);
    const ts = blockTs[block];
    const base = { tx: tx.hash, block, ts, time: new Date(ts * 1000).toISOString().replace(".000", "") };
    if (rc.status !== "0x1") continue;
    // Which unions does this tx touch in the Core? Skip other unions.
    const cl = rc.logs.filter((l) => l.address.toLowerCase() === CORE);
    const touchesUnion = cl.some(hasUnion);
    const nin = rc.logs.filter((l) => NIN_TOKENS.includes(l.address.toLowerCase()) && l.topics[0] === TRANSFER)
      .map((l) => ({ from: topicAddr(l.topics[1]), to: topicAddr(l.topics[2]), amount: BigInt(l.data), token: l.address.toLowerCase(), logIndex: Number(l.logIndex) }))
      .filter((t) => t.from === CORE || t.to === CORE);
    let call = null;
    const to = (tx.to || "").toLowerCase();
    try {
      if (to === CORE) call = coreIface.parseTransaction({ data: tx.input });
      else if (to === FXPOOL) call = fxIface.parseTransaction({ data: tx.input });
    } catch { /* an older or unknown function */ }
    const callUnion = call && call.args && call.args.unionAddr ? call.args.unionAddr.toLowerCase() : null;
    if (!touchesUnion && callUnion !== UNION) {
      if (nin.length && !callUnion) unknown.push({ ...base, to, selector: tx.input.slice(0, 10), nin: nin.map((t) => ({ ...t, amount: t.amount.toString() })) });
      continue;
    }
    const used = new Set(); // nIN transfers explained by a Core event
    const take = (pred) => { const t = nin.find((x) => !used.has(x.logIndex) && pred(x)); if (t) used.add(t.logIndex); return t; };
    for (const l of cl) {
      const t0 = l.topics[0];
      if (t0 === LC_V0 || t0 === LC_V1) {
        const d = ethers.AbiCoder.defaultAbiCoder().decode(t0 === LC_V0 ? ["address", "bytes32", "uint256", "uint16", "uint40"] : ["address", "bytes32", "uint256", "uint16", "uint40", "bool"], l.data);
        const out = take((x) => x.from === CORE && x.to === d[0].toLowerCase() && x.amount === d[2]);
        steps.push({ ...base, kind: "claim", layout: t0 === LC_V0 ? "v0" : "v1", loanId: l.topics[2], borrower: d[0].toLowerCase(), amount: d[2].toString(), rateBP: Number(d[3]), paidOut: !!out });
        continue;
      }
      let ev;
      try { ev = coreIface.parseLog(l); } catch { continue; }
      if (!ev || !hasUnion(l)) continue;
      const a = ev.args;
      switch (ev.name) {
        case "Deposit": {
          const tin = take((x) => x.to === CORE && x.amount === a.amount);
          steps.push({ ...base, kind: Number(a.tranche) === 0 ? "deposit_junior" : "deposit_senior", investor: a.investor.toLowerCase(), amount: a.amount.toString(), shares: a.sharesOut.toString(), via: to === FXPOOL ? "cash_scan" : tin ? "transfer" : "other" });
          break;
        }
        case "UnbondRequested":
          steps.push({ ...base, kind: Number(a.tranche) === 0 ? "unbond_junior" : "unbond_senior", investor: a.investor.toLowerCase(), shares: a.shares.toString(), snap: a.principalSnap.toString() });
          break;
        case "Claimed":
          take((x) => x.from === CORE && x.amount === a.amount);
          steps.push({ ...base, kind: Number(a.tranche) === 0 ? "claim_junior" : "claim_senior", investor: a.investor.toLowerCase(), amount: a.amount.toString() });
          break;
        case "YieldClaimed":
          take((x) => x.from === CORE && x.amount === a.amount);
          steps.push({ ...base, kind: "yield_claimed", tranche: Number(a.tranche), investor: a.investor.toLowerCase(), amount: a.amount.toString() });
          break;
        case "LoanClaimed": {
          const out = take((x) => x.from === CORE && x.to === a.borrower.toLowerCase() && x.amount === a.amount);
          steps.push({ ...base, kind: "claim", layout: "v2", loanId: a.loanId, borrower: a.borrower.toLowerCase(), amount: a.amount.toString(), rateBP: Number(a.rateBP), fastDraw: a.fastDraw, paidOut: !!out });
          break;
        }
        case "LoanAccepted":
          take((x) => x.from === CORE && x.amount === a.amount);
          steps.push({ ...base, kind: "accept", loanId: a.loanId, borrower: a.borrower.toLowerCase(), amount: a.amount.toString() });
          break;
        case "LoanRepaid":
          steps.push({ ...base, kind: "repaid_event", loanId: a.loanId, interest: a.interestPaid.toString(), principal: a.principalPaid.toString() });
          break;
        case "LoanDefaulted":
          steps.push({ ...base, kind: "default", loanId: a.loanId });
          break;
        case "LoanRemoved":
          steps.push({ ...base, kind: "remove", loanId: a.loanId, borrower: a.borrower.toLowerCase() });
          break;
        case "TreasuryBurnedForExpiry":
          take((x) => x.from === CORE && x.amount === a.burned);
          steps.push({ ...base, kind: "treasury_burn", amount: a.burned.toString() });
          break;
      }
    }
    // Money moves no Core event explains: tie them to the call.
    for (const t of nin) {
      if (used.has(t.logIndex)) continue;
      const fn = call ? call.name : tx.input.slice(0, 10);
      if (call && call.name === "repayLoan" && t.to === CORE) {
        steps.push({ ...base, kind: "repay", loanId: call.args.loanId, amount: t.amount.toString(), via: "direct" });
      } else if (call && call.name === "cashScanMint" && Number(call.args.purpose) === 1 && t.to === CORE) {
        steps.push({ ...base, kind: "repay", loanId: call.args.loanId, amount: t.amount.toString(), via: "cash_scan" });
      } else if (call && call.name === "cashScanMint" && Number(call.args.purpose) === 0 && t.to === CORE) {
        steps.push({ ...base, kind: "credit_junior_cash", amount: t.amount.toString(), via: "cash_scan" });
      } else if (call && call.name === "withdrawUnionTreasury") {
        const { fromRainy, deposit } = call.args;
        steps.push({ ...base, kind: deposit ? "treasury_deposit" : fromRainy ? "rainy_withdraw" : "treasury_withdraw", amount: t.amount.toString() });
      } else {
        steps.push({ ...base, kind: "unexplained_transfer", fn, from: t.from, to: t.to, amount: t.amount.toString() });
      }
    }
    // A repayment with no money move left over: its transfer was matched by nothing else, so record the call.
    if (call && call.name === "repayLoan" && !steps.some((s) => s.tx === tx.hash && s.kind === "repay")) {
      steps.push({ ...base, kind: "repay", loanId: call.args.loanId, amount: call.args.amount.toString(), via: "call_only" });
    }
  }
  // Repayments carry their own transfer; the LoanRepaid event of the same tx only says the loan closed.
  for (const s of steps) if (s.kind === "repaid_event") s.closedInTx = steps.some((r) => r.tx === s.tx && r.kind === "repay");

  // 5. the snapshot: the union's state at the block, read from the contracts
  const p = new ethers.JsonRpcProvider(STATE_RPC, 137, { staticNetwork: true });
  const at = { blockTag: TO };
  const core = new ethers.Contract(CORE, coreIface, p);
  const viewer = new ethers.Contract(VIEWER, viewerIface, p);
  const loanType = ethers.encodeBytes32String("GroundUp Fund");
  const jm = await core.getJuniorMarket(UNION, loanType, at);
  const sm = await core.getSeniorMarket(UNION, at);
  const jr = await viewer.getFundTotalsByTranche(0, UNION, loanType, at);
  const sr = await viewer.getFundTotalsByTranche(1, UNION, loanType, at);
  const blk = await p.getBlock(TO);
  const s18 = (v) => v.toString();
  const snapshot = {
    block: TO, time: new Date(blk.timestamp * 1000).toISOString().replace(".000", ""), rpc: STATE_RPC.replace(/\/v2\/.*/, "/v2/…"),
    juniorDeposits: s18(jr.totalDeposits), seniorDeposits: s18(sr.totalDeposits),
    outstandingPrincipal: s18(await core.unionBorrowsAgg(UNION, at)),
    juniorCash: s18(jm.cash), seniorCash: s18(sm.cash),
    juniorIndex: s18(jm.index), seniorIndex: s18(sm.index), juniorShares: s18(jm.totalShares), seniorShares: s18(sm.totalShares),
    treasury: s18(await core.unionTreasury(UNION, at)), rainy: s18(await core.unionRainyDay(UNION, at)),
    claimable: s18(await core.unionClaimable(UNION, at)),
    treasuryFeeBP: Number(await core.treasuryFeeBP(at)), rainyFeeBP: Number(await core.rainyFeeBP(at)),
  };

  // Every loan's stored state at the block: a cross-check for the tape (not replayed).
  const loanState = {};
  for (const id of [...new Set(steps.filter((x) => x.kind === "claim").map((x) => x.loanId))]) {
    const l = await cached(`loan_${TO}_${id}`, async () => {
      const r = await core.loans(UNION, id, at);
      return { principal: s18(r.principal), rateBP: Number(r.rateBP), createTs: Number(r.createTs), drawdownTs: Number(r.drawdownTs),
        principalPaid: s18(r.principalPaid), interestPaid: s18(r.interestPaid), interestAccrued: s18(r.interestAccrued), lastAccrualTs: Number(r.lastAccrualTs),
        fundedFromJunior: s18(r.fundedFromJunior), fundedFromSenior: s18(r.fundedFromSenior), defaulted: r.defaulted, liquidated: r.liquidated };
    });
    loanState[id] = l;
  }
  snapshot.loans = loanState;

  const counts = {};
  for (const s of steps) counts[s.kind] = (counts[s.kind] || 0) + 1;
  const tape = {
    about: "Polygon GenericFundCore history of the Mother Theresa union up to the 30 Jul 2026 audit snapshot. Amounts in nIN wei (18 decimals). Built by scripts/replay/fetch_tape.mjs.",
    union: UNION, core: CORE, nin: NIN_TOKENS, fromBlock: FROM, toBlock: TO,
    counts, snapshot, steps, otherUnionsOrUnmatched: unknown,
  };
  fs.writeFileSync(path.join(HERE, `tape-${OUT}.json`), JSON.stringify(tape, null, 1) + "\n");

  // The replay lines: "<ts> <kind> <fields…>", amounts in stroops (7 decimals, truncated), ids as hex.
  const st = (wei) => (BigInt(wei) / 10n ** 11n).toString();
  const lines = [`# tape ${OUT}: union ${UNION}, blocks ${FROM}..${TO}; amounts in stroops (nIN 7 decimals)`];
  const sn = snapshot;
  const ls = Object.values(sn.loans);
  const interestPaid = ls.reduce((a, l) => a + BigInt(l.interestPaid), 0n);
  const open = ls.filter((l) => !l.liquidated && BigInt(l.principal) > 0n).length;
  lines.push("# snapshot block juniorValue seniorValue outstandingPrincipal juniorCash seniorCash treasury rainy interestPaidAllLoans openLoans");
  lines.push(`# snapshot ${sn.block} ${st(sn.juniorDeposits)} ${st(sn.seniorDeposits)} ${st(sn.outstandingPrincipal)} ${st(sn.juniorCash)} ${st(sn.seniorCash)} ${st(sn.treasury)} ${st(sn.rainy)} ${st(interestPaid)} ${open}`);
  for (const s of steps) {
    const f = (() => {
      switch (s.kind) {
        case "deposit_junior": case "deposit_senior": return [s.investor, st(s.amount)];
        case "unbond_junior": case "unbond_senior": return [s.investor, st(s.snap)];
        case "claim_junior": case "claim_senior": case "yield_claimed": return [s.investor, st(s.amount)];
        case "claim": return [s.loanId, s.borrower, st(s.amount), s.rateBP, s.paidOut || s.fastDraw ? 1 : 0];
        case "accept": return [s.loanId];
        case "repay": return [s.loanId, st(s.amount)];
        case "repaid_event": return [s.loanId, s.closedInTx ? 1 : 0];
        case "remove": case "default": return [s.loanId];
        case "treasury_deposit": case "treasury_withdraw": case "rainy_withdraw": case "treasury_burn": case "credit_junior_cash": return [st(s.amount)];
        default: return [st(s.amount || 0)];
      }
    })();
    lines.push([s.ts, s.kind, ...f].join(" "));
  }
  fs.writeFileSync(path.join(HERE, `tape-${OUT}.txt`), lines.join("\n") + "\n");
  console.log("steps", counts, "unmatched transfers of other txs", unknown.length);
}

main().catch((e) => { console.error(e); process.exit(1); });
