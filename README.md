# osuPvM

**Clientless 4K & 7K Player vs. Map ranked ladder and practice platform for osu!lazer.**

Log in with your osu! account in the browser, click **Queue** (ranked) or **Practice** (unranked skillset training), play the assigned beatmap + custom rate in **osu!lazer**, and get automatic score verification plus server-side **replay UR, early/late offset, per-column/hand stability, LN release, and section failure diagnostics**—with **zero desktop client or overlay to install**.

---

## Features

- **Strictly clientless & osu!lazer-only:** Authenticates via osu! API v2 OAuth2, validates custom lazer speed mods (`DT`/`NC`/`HT`/`DC` `speed_change`), and rejects osu!stable / Classic (`CL`) and disallowed mods (`NF`, `EZ`, `HO`, `NR`, `DA`, `RD`, etc.).
- **Dual 4K & 7K Ladders:** Independent player ratings, map ratings, leaderboards, and skillset profiles for 4K and 7K.
- **Upgraded Glicko-2+ Rating Engine:**
  - **4-Stage Initial Map Elo Seeding (`osupvm-indexer`):**
    1. **Primary (`ms-calc`, MIT):** ManiaScope's biomechanical accuracy-loss model across 4K & 7K, RC & LN, OD hit windows, and custom rates, mapped onto keymode-calibrated Dan Elo curves (`rosu-pp` stars kept for display).
    2. **Secondary Ensemble + Dynamic RD:** Blends **XDC1** (MIT, 4K Rice ≥ 10th Dan) and **Proj7k** (MIT, 7K) to sharpen top-end estimates and set disagreement-driven initial `RD` (`85–220`).
    3. **Empirical Cold-Start Calibration:** Reads ManiaScope's `public.msp` `mb`/`mbr` residuals via HTTP Range (header-only, ~3 MB cached) plus non-censored live osu! API v2 tail-accuracy/pass-rate calibration for brand-new/future ranked maps.
    4. **Rate-Curve Preservation:** Damped whole-beatmap shift + seed-aware rate monotonicity lets 1 match calibrate sibling rates without distorting per-chart rate elasticity.
  - **Player Top-100 Seeding:** New players signing in with osu! are seeded on the exact same Elo scale by matching their `scores/best` top-100 mania plays against the catalog (with keymode-specific 4K/7K pp fallback).
  - **Continuous accuracy-margin outcomes** centered at `95.0%` (99% beats 95.1%, and a 94.5% near-miss loses less than an 85% run) for faster convergence than pure binary win/loss.
  - **6-axis player skillset offsets** (`Stream`, `Chordstream`, `Jack`, `Tech`, `LN`, `Stamina`) powering **"Practice Weakest Skill"** matchmaking.
  - **Tetr.io-style rank tiers** (`D` at 500 up to `X` at 2400).
- **Server-Side Replay UR & Coaching (Zero Client Install):** Because osu!lazer saves a replay for every submitted passing score, a throttled background worker downloads `.osr` replays from osu! API v2, pairs them with cached `.osu` chart text, and extracts:
  - Unstable Rate (UR), mean hit offset (early/late ms), and hit-error histogram
  - Per-column and Left vs. Right hand accuracy, UR, and miss breakdown
  - LN release offset & early-release percentage
  - Top 3 weakest 10-second sections aligned to the chart's pattern timeline (`Jack`, `Chordstream`, `Tech`, `LN`, `Stream`)
- **Ultra-Low Memory Architecture (~40–75 MB live RAM):**
  - Single **Rust** binary (`axum` + embedded **SQLite WAL** with 16 MB page cache + in-memory leaderboards — no Redis, no Postgres/MySQL, no Node runtime, no GPU). Heavy calculators (`ms-calc`, XDC1, Proj7k) stay isolated in `osupvm-indexer`.
  - Runs comfortably on a **256–512 MB RAM** VPS or Cloud Run container (`min-instances=0` scale-to-zero).
  - Optional **Cloud Firestore write-through persistence** with **64 gzip-compressed map shards** (`map_shards/shard_00..shard_63`), keeping cold-start hydration at ≤ 64 Firestore reads and minimal Enterprise read/write KiB units.
  - Map indexing runs **offline or via daily GitHub Actions** (`osupvm-indexer`) so heavy chart calculation never touches the live server's RAM.

---

## Quick Start (Local Development)

1. Copy the environment template:
   ```bash
   cp .env.example .env
   ```
   By default `.env.example` sets `DEV_MODE=true`, which seeds a starter catalog of 4K & 7K maps and enables **Demo Login** + simulated score submission so you can test the full UI and replay UR diagnostics immediately without osu! OAuth keys.

2. Run the server:
   ```bash
   cargo run -p osupvm-server
   ```
   Open `http://localhost:8080`.

3. Run all unit tests:
   ```bash
   cargo test --workspace
   ```

---

## Production Setup (Real osu! OAuth2)

1. Create an OAuth application at `https://osu.ppy.sh/home/account/edit#oauth`:
   - **Callback URL:** `https://your-domain.com/api/auth/callback`
2. Configure `.env`:
   ```env
   PUBLIC_URL=https://your-domain.com
   OSU_CLIENT_ID=your_client_id
   OSU_CLIENT_SECRET=your_client_secret
   OSU_CALLBACK_URL=https://your-domain.com/api/auth/callback
   SESSION_SECRET=<openssl rand -hex 32>
   ADMIN_TOKEN=<openssl rand -hex 32>
   DEV_MODE=false
   # Optional: Cloud Firestore persistence for stateless Cloud Run deployments
   FIRESTORE_PROJECT=your-gcp-project
   FIRESTORE_DATABASE=osupvm-db
   ```
3. Launch with Docker Compose (capped at 512 MB RAM):
   ```bash
   docker compose up -d --build
   ```

---

## Indexing Ranked 4K & 7K Maps (`osupvm-indexer`)

Keep map seeding completely off your live server by running `osupvm-indexer` locally or via the included daily GitHub Action (`.github/workflows/index-maps.yml`). API uploads are automatically grouped by Firestore shard (`beatmap_id % 64`) so each shard document is written once per bulk upload:

```bash
# Fetch ranked 4K & 7K maps from osu! API v2, seed via ms-calc + XDC1/Proj7k + empirical priors, and push to your live server
cargo run --release -p osupvm-indexer -- fetch-osu \
  --pages 10 \
  --sort plays_desc \
  --query "keys=4" \
  --max-maps 500 \
  --concurrency 10 \
  --rates 0.85,0.9,1.0,1.1,1.2,1.3 \
  --maniascope-public auto \
  --calibrate-scores \
  --api-url https://your-domain.com/api/admin/maps/import

# Recalculate outdated maps on a live server with the 4-stage ms-calc-v2 pipeline
cargo run --release -p osupvm-indexer -- recalculate \
  --api-url https://your-domain.com \
  --only-outdated \
  --maniascope-public auto \
  --calibrate-scores

# Or import pre-computed external JSON ratings
cargo run --release -p osupvm-indexer -- import-external \
  --json ratings.json \
  --api-url https://your-domain.com/api/admin/maps/import
```

---

## License

Released under the **MIT License** — see [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE).
