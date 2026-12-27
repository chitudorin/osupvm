# osuPvM

**Clientless 4K & 7K Player vs. Map ranked ladder and practice platform for osu!lazer.**

Log in with osu! in the browser, queue Ranked or Practice, play the assigned map + custom rate in **osu!lazer**, and get automatic score verification and continuous Glicko-2+ rating updates — with no desktop client or overlay.

## Highlights

- **Clientless & osu!lazer-only:** Authenticates via osu! API v2 OAuth2, validates custom lazer rate mods (`DT`/`NC`/`HT`/`DC` `speed_change`), and rejects osu!stable / Classic (`CL`) and unranked mods.
- **Independent 4K & 7K Ladders:** Continuous Glicko-2+ outcomes (centered at `95.0%` acc), top-100 new-player seeding, Practice queue with target accuracy slider (`92%`–`99%`), and `D`–`X` rank tiers.
- **Offline Map Seeding (`osupvm-indexer`):** 4-stage initial map Elo seeding (`ms-calc`, XDC1/Proj7k ensemble, ManiaScope + live-score calibration, `rosu-pp` stars) runs offline or via daily GitHub Actions.
- **Ultra-lean Runtime (~30–60 MB RAM):** Single static Rust binary (`axum`, embedded pre-gzipped `web/` assets, compact binary arena store) with optional Cloud Firestore write-through persistence (`64` map shards + `16` match shards).

## Local Development

```bash
cp .env.example .env          # DEV_MODE=true enables Demo Login + starter catalog
cargo run -p osupvm-server    # http://localhost:8080
cargo test --workspace        # run unit tests
```

## Configuration

Create an osu! OAuth application at `https://osu.ppy.sh/home/account/edit#oauth` with callback URL `<PUBLIC_URL>/api/auth/callback`.

| Variable | Required | Notes |
| --- | --- | --- |
| `PUBLIC_URL` | Prod | External base URL (e.g. `https://osupvm.example.com`) |
| `OSU_CLIENT_ID` | Prod | osu! OAuth2 client ID |
| `OSU_CLIENT_SECRET` | Prod | osu! OAuth2 client secret |
| `OSU_CALLBACK_URL` | Optional | Defaults to `${PUBLIC_URL}/api/auth/callback` |
| `SESSION_SECRET` | Prod | Random 32-byte hex string (`openssl rand -hex 32`) |
| `ADMIN_TOKEN` | Optional | Bearer token for `/api/admin/maps/import` |
| `DEV_MODE` | Optional | Set `false` in production (default `false` in Docker) |
| `DB_PATH` | Optional | Local binary DB path (default `/app/data/osupvm.db` in Docker) |
| `FIRESTORE_PROJECT` | Cloud Run | GCP project ID; enables Firestore write-through persistence |
| `FIRESTORE_DATABASE` | Cloud Run | Firestore database ID (default `osupvm-db`) |

## Deploy with Docker

### Docker Compose (recommended for VPS)

Persists `/app/data` in a named volume and caps memory at `512M`:

```bash
cp .env.example .env
# Edit .env: set DEV_MODE=false, PUBLIC_URL, OSU_CLIENT_ID, OSU_CLIENT_SECRET, SESSION_SECRET, ADMIN_TOKEN
docker compose up -d --build
```

### Docker CLI

```bash
docker build -t osupvm .
docker run -d --name osupvm --restart unless-stopped \
  -p 8080:8080 --env-file .env -v osupvm_data:/app/data osupvm
```

## Deploy with Google Cloud Run

Cloud Run builds the multi-stage `FROM scratch` `Dockerfile` directly and runs comfortably at `256Mi` RAM with scale-to-zero (`--min-instances=0`). Enable Cloud Run, Cloud Build, Firestore, and Secret Manager APIs in your GCP project, and ensure the Cloud Run runtime service account has `roles/datastore.user` and `roles/secretmanager.secretAccessor`.

> Keep `--max-instances=1` so the in-memory store stays single-writer with Firestore shards.

```bash
export PROJECT_ID="your-gcp-project-id"
export REGION="us-east1"

# 1. Create a Firestore Native database for persistence across cold starts
gcloud firestore databases create \
  --project="${PROJECT_ID}" --database=osupvm-db \
  --location="${REGION}" --type=firestore-native --quiet

# 2. Store sensitive values in Secret Manager
printf '%s' 'your_osu_client_secret' | gcloud secrets create osu-client-secret --project="${PROJECT_ID}" --data-file=- --quiet
openssl rand -hex 32 | tr -d '\n' | gcloud secrets create osupvm-session-secret --project="${PROJECT_ID}" --data-file=- --quiet
openssl rand -hex 32 | tr -d '\n' | gcloud secrets create osupvm-admin-token --project="${PROJECT_ID}" --data-file=- --quiet

# 3. Build and deploy from source
gcloud run deploy osupvm \
  --source=. \
  --project="${PROJECT_ID}" \
  --region="${REGION}" \
  --allow-unauthenticated \
  --memory=256Mi \
  --min-instances=0 \
  --max-instances=1 \
  --set-env-vars="DEV_MODE=false,PUBLIC_URL=https://your-domain.com,OSU_CLIENT_ID=your_client_id,FIRESTORE_PROJECT=${PROJECT_ID},FIRESTORE_DATABASE=osupvm-db" \
  --set-secrets="OSU_CLIENT_SECRET=osu-client-secret:latest,SESSION_SECRET=osupvm-session-secret:latest,ADMIN_TOKEN=osupvm-admin-token:latest" \
  --quiet
```

If you use the generated `.run.app` URL instead of a custom domain, update `PUBLIC_URL` after the first deploy and set `<PUBLIC_URL>/api/auth/callback` in your osu! OAuth app:

```bash
gcloud run services update osupvm \
  --project="${PROJECT_ID}" --region="${REGION}" \
  --update-env-vars="PUBLIC_URL=https://your-service-url.a.run.app" --quiet
```

## Indexing Maps (`osupvm-indexer`)

Run map seeding locally or via `.github/workflows/index-maps.yml` (configure repository secrets `OSU_CLIENT_ID`, `OSU_CLIENT_SECRET`, `ADMIN_TOKEN`, and `OSUPVM_API_URL`):

```bash
cargo run --release -p osupvm-indexer -- fetch-osu \
  --pages 10 --sort plays_desc --query "keys=4" \
  --max-maps 500 --concurrency 10 \
  --rates 0.85,0.9,1.0,1.1,1.2,1.3 \
  --maniascope-public auto --calibrate-scores \
  --api-url https://your-domain.com/api/admin/maps/import
```

## License

Released under the **GNU Affero General Public License v3.0 or later (`AGPL-3.0-or-later`)** — see [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE).
