Great—let’s pick **one** and make it sing with ANK.

# Pick: ANK-tuned **Volatility-Weighted TWAP (vTWAP)** on 1inch LOP

**Why this wins:** TWAP is on their idea list, but we’ll ship a **quantified, volatility-aware** variant that sizes slices and sets per-slice limits from ANK’s analytics—so you can prove lower implementation shortfall vs. naive TWAP using your backtester. The whole thing is **CLI-only** and built directly on **`@1inch/limit-order-sdk`** (order build/sign/submit + optional forked fill tests). ([GitHub][1])

---

## What you’ll build (single repo)

```
ank-lop-vtwap/
  cli/
    vtwap-plan.ts          # compute slice schedule from ANK stats
    vtwap-submit.ts        # build/sign/submit LimitOrders to 1inch orderbook
    vtwap-cancel.ts        # mass-cancel by nonce domain or let TTLs expire
  sim/
    run-ank.ts             # call your ANK API; output IS/slippage metrics
  test/
    fork-fill.spec.ts      # (optional) Hardhat/Foundry fork: build calldata, dry-run fill
  README.md                # quickstart, diagrams, metrics tables, judging checklist
```

* **Limit orders (not RFQ-only):** use `LimitOrder` + `MakerTraits` for expiry/nonce, sign EIP-712, and **submit to the 1inch Orderbook via SDK `Api`**. ([GitHub][1])
* (Optional) **Local fork fill test:** build taker calldata with `LimitOrderContract.getFillOrderCalldata(...)` to prove executability. ([GitHub][1])

---

## Core flow

1. **Plan slices from ANK**

   * Pull a short window (e.g., last 7–30d) from your ANK API; compute realized vol and microstructure stats per interval.
   * Allocate **bigger slices when vol is low**, **smaller but more frequent** when vol spikes.
   * For each slice, derive a **limit price band** (mid ± k·vol) and a **TTL** (e.g., 2–5 min) to time-bucket fills.

2. **Create & submit orders with `@1inch/limit-order-sdk`**

   ```ts
   import {
     LimitOrder, MakerTraits, Address, Sdk,
     randBigInt, FetchProviderConnector
   } from "@1inch/limit-order-sdk";
   import { Wallet } from "ethers";

   const maker = new Wallet(process.env.PRIVKEY!);
   const sdk = new Sdk({
     authKey: process.env.ONEINCH_API_KEY!,   // from portal
     networkId: 1,
     httpConnector: new FetchProviderConnector()
   });

   // for each slice:
   const expiration = BigInt(Math.floor(Date.now()/1000)) + 180n; // 3 min TTL
   const traits = MakerTraits
     .default()
     .withExpiration(expiration)
     .withNonce(randBigInt((1n<<48n)-1n));   // 48-bit nonce

   const order = await sdk.createOrder({
     makerAsset: new Address(TOKEN_IN),
     takerAsset: new Address(TOKEN_OUT),
     makingAmount: BigInt(slice.making),
     takingAmount: BigInt(slice.taking),
     maker: new Address(maker.address),
   }, traits);

   const typed = order.getTypedData();
   const sig = await maker.signTypedData(typed.domain, { Order: typed.types.Order }, typed.message);

   await sdk.submitOrder(order, sig);  // posts to the 1inch Orderbook
   ```

   *The SDK exposes LimitOrder creation, signing, **orderbook API** (`Api.submitOrder/getOrders…`), and calldata builders for filling.* ([GitHub][1])

3. **(Optional) forked fill check**

   * Build taker calldata via `LimitOrderContract.getFillOrderCalldata(...)` and simulate on a fork to show it’s fillable at/inside your limit. ([GitHub][1])

4. **Measure with ANK**

   * Run **naive TWAP vs. ANK-vTWAP** over identical windows.
   * Output: **implementation shortfall**, **slippage**, **fill ratio**, **time-to-completion**.
   * Include small markdown tables & plots in `README.md`.

---

## What’s “new” vs vanilla TWAP

* **Volatility-weighted sizing & cadence** (data-driven from ANK).
* **Per-slice price bands + TTLs** for precise time-bucketing on the 1inch orderbook (no UI needed).
* **Deterministic, reproducible benchmarks** produced by ANK, not anecdotes.

This directly hits judging: **innovation**, **code completeness** (CLI + tests), and **docs with quantified results**. The SDK choice keeps surface area tiny and official. ([GitHub][1])

---

## Submission checklist (tight)

* **CLI**: `vtwap-plan`, `vtwap-submit`, `vtwap-cancel`.
* **Docs**: quickstart, env vars, config example, diagrams, **metrics table** (vTWAP vs TWAP).
* **Tests**: one forked fill spec or SDK unit tests (repo already shows test setup & Foundry integration). ([GitHub][1])
* **Git history**: incremental commits over the weekend (no “one-commit” dump).

---

## Gotchas & guardrails

* **Short TTLs** per slice to avoid stale orders; schedule next slice only after previous TTL.
* **Nonce domaining** (48-bit nonces from SDK) to simplify bulk cancellation later. ([GitHub][1])
* **Amount/price rounding** to token decimals; pre-check min trade sizes.
* **Orderbook status polling** via SDK `Api.getOrdersByMaker` for telemetry in ANK reports. ([GitHub][1])

If you want, I can output a tiny `config.example.json` and the exact CLI skeleton you can paste into `ank/apps/tools/`.

[1]: https://github.com/1inch/limit-order-sdk "GitHub - 1inch/limit-order-sdk"
