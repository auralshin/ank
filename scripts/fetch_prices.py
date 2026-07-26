#!/usr/bin/env python3
"""Download real OHLCV history into the CSV layout `ank-data` reads.

DATA SOURCE
    Binance public REST API, `GET /api/v3/klines`
    <https://developers.binance.com/docs/binance-spot-api-docs/rest-api>
    No API key, no account, no authentication. Spot market, USDT-quoted by
    default.

LICENSING
    This script only fetches; it makes no claim to the data. Binance's terms of
    use, rate limits, and any redistribution restrictions are YOUR
    responsibility to read and comply with, as is checking that the market data
    is fit for whatever you do with it. Some jurisdictions block the endpoint
    outright. Nothing here is investment advice.

    Downloaded CSVs are gitignored (`**/*.csv`, with only `apps/api/data/**`
    exempted) — do not commit them.

USAGE
    python3 scripts/fetch_prices.py --asset ETH --days 30 --out ./data/prices

    Writes `<out>/eth_consolidated.csv` with header
    `timestamp,open,high,low,close,volume`, timestamps in UNIX seconds. Point
    the engine at the *parent* of `--out`:

        CsvPriceSource::new("./data")     // reads ./data/prices/eth_...csv

Standard library only; no pip install required.
"""

from __future__ import annotations

import argparse
import csv
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

KLINES_URL = "https://api.binance.com/api/v3/klines"

# Binance lists the wrapped/liquid-staked variants under their base ticker, or
# not at all; map the names the engine uses onto tradable spot symbols.
BASE_ALIASES = {
    "WETH": "ETH",
    "WBTC": "BTC",
    "WSTETH": "STETH",
}

# Binance caps a klines response at 1000 rows.
PAGE_LIMIT = 1000

# Interval names Binance accepts, with their length in seconds. Used to page
# forward and to sanity-check `--interval`.
INTERVAL_SECONDS = {
    "1m": 60,
    "3m": 180,
    "5m": 300,
    "15m": 900,
    "30m": 1800,
    "1h": 3600,
    "2h": 7200,
    "4h": 14400,
    "6h": 21600,
    "8h": 28800,
    "12h": 43200,
    "1d": 86400,
    "3d": 259200,
    "1w": 604800,
}

USER_AGENT = "ank-fetch-prices/1.0 (+https://github.com/auralshin/ank)"


def http_get_json(url: str, params: dict, timeout: float, retries: int = 3):
    """GET `url?params` and parse JSON, retrying on transient failures."""
    query = urllib.parse.urlencode(params)
    request = urllib.request.Request(
        f"{url}?{query}", headers={"User-Agent": USER_AGENT}
    )
    for attempt in range(retries):
        try:
            with urllib.request.urlopen(request, timeout=timeout) as response:
                return json.loads(response.read().decode("utf-8"))
        except urllib.error.HTTPError as exc:
            body = exc.read().decode("utf-8", "replace")[:300]
            # 4xx other than 429 is a bad request: retrying cannot fix it.
            if exc.code != 429 and exc.code < 500:
                raise SystemExit(f"HTTP {exc.code} from {url}: {body}")
            if attempt == retries - 1:
                raise SystemExit(f"HTTP {exc.code} from {url} after retries: {body}")
        except (urllib.error.URLError, TimeoutError, json.JSONDecodeError) as exc:
            if attempt == retries - 1:
                raise SystemExit(f"request to {url} failed: {exc}")
        # Back off before retrying; the endpoint is shared and rate limited.
        time.sleep(2 ** attempt)
    raise SystemExit("unreachable")


def fetch_klines(symbol: str, interval: str, start_ms: int, end_ms: int, timeout: float):
    """Page through klines for `symbol`, oldest first, as raw Binance rows."""
    step_ms = INTERVAL_SECONDS[interval] * 1000
    rows = []
    cursor = start_ms
    while cursor < end_ms:
        page = http_get_json(
            KLINES_URL,
            {
                "symbol": symbol,
                "interval": interval,
                "startTime": cursor,
                "endTime": end_ms,
                "limit": PAGE_LIMIT,
            },
            timeout,
        )
        if not page:
            break
        rows.extend(page)
        # Open time of the last row; resume one interval later.
        cursor = int(page[-1][0]) + step_ms
        if len(page) < PAGE_LIMIT:
            break
        print(f"  {symbol}: {len(rows)} bars...", file=sys.stderr)
        time.sleep(0.25)
    return rows


def write_csv(path: str, rows) -> int:
    """Write Binance klines as `timestamp,open,high,low,close,volume` seconds."""
    seen = set()
    with open(path, "w", newline="") as handle:
        writer = csv.writer(handle)
        writer.writerow(["timestamp", "open", "high", "low", "close", "volume"])
        written = 0
        for row in rows:
            # Kline layout: [openTime, open, high, low, close, volume, ...].
            ts = int(row[0]) // 1000
            if ts in seen:
                continue
            seen.add(ts)
            writer.writerow([ts, row[1], row[2], row[3], row[4], row[5]])
            written += 1
    return written


def parse_args(argv):
    parser = argparse.ArgumentParser(
        description="Fetch real OHLCV history into the ank CSV layout.",
        epilog="Data from the Binance public API; its terms of use are yours to honour.",
    )
    parser.add_argument(
        "--asset",
        action="append",
        required=True,
        metavar="SYM",
        help="asset ticker, e.g. ETH. Repeat or comma-separate for several.",
    )
    parser.add_argument(
        "--days", type=int, default=30, help="days of history to fetch (default 30)"
    )
    parser.add_argument(
        "--out", required=True, metavar="DIR", help="output directory for the CSVs"
    )
    parser.add_argument(
        "--interval",
        default="1h",
        choices=sorted(INTERVAL_SECONDS, key=lambda k: INTERVAL_SECONDS[k]),
        help="bar interval (default 1h)",
    )
    parser.add_argument(
        "--quote", default="USDT", help="quote asset for the pair (default USDT)"
    )
    parser.add_argument(
        "--timeout", type=float, default=30.0, help="per-request timeout in seconds"
    )
    args = parser.parse_args(argv)

    if args.days <= 0:
        parser.error("--days must be positive")
    assets = [a.strip().upper() for spec in args.asset for a in spec.split(",")]
    args.assets = [a for a in assets if a]
    if not args.assets:
        parser.error("--asset produced no tickers")
    return args


def main(argv=None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    os.makedirs(args.out, exist_ok=True)

    end_ms = int(time.time() * 1000)
    start_ms = end_ms - args.days * 86_400_000
    quote = args.quote.upper()

    failures = 0
    for asset in args.assets:
        pair = f"{BASE_ALIASES.get(asset, asset)}{quote}"
        print(f"{asset}: fetching {pair} {args.interval} for {args.days}d", file=sys.stderr)
        try:
            rows = fetch_klines(pair, args.interval, start_ms, end_ms, args.timeout)
        except SystemExit as exc:
            # One unlisted pair should not abandon the rest of the batch.
            print(f"{asset}: {exc}", file=sys.stderr)
            failures += 1
            continue
        if not rows:
            print(f"{asset}: no data returned for {pair}", file=sys.stderr)
            failures += 1
            continue
        path = os.path.join(args.out, f"{asset.lower()}_consolidated.csv")
        count = write_csv(path, rows)
        print(f"{asset}: wrote {count} bars to {path}", file=sys.stderr)

    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
