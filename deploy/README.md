# Deployment

Layout:

| Path | Purpose |
|---|---|
| `compose/compose.yml` | Full stack: NATS, OTel collector, gateway |
| `compose/compose.dev.yml` | Infrastructure only, for `cargo run` |
| `compose/collector.yml` | OTel collector configuration |
| `config/boot.settings.yml` | Non-secret gateway config (mounted) |
| `docker/gateway.Dockerfile` | Gateway image |
| `env/*.env.example` | Per-service environment templates |
| `scripts/` | Build and deploy helpers |
| `systemd/` | Bare-metal alternative to Docker |

## Prerequisites

- Docker with Compose v2
- `just` (optional, for the root Justfile)
- A Discord bot token

## Local development

Infrastructure in Docker, application via Cargo:

    just dev-infra
    OTEL_SDK_DISABLED=true BOT_TOKEN=... cargo run -p bot-gateway

The root `boot.settings.yml` points at `localhost:4222` for local development. The gateway reads
`boot.settings.yml` from the current directory by default; set `HARTEX_BOOT_SETTINGS` to use a
different path. In containers, `deploy/config/boot.settings.yml` is mounted at `/etc/hartex/`.

To export metrics during local development, drop `OTEL_SDK_DISABLED` and set
`OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4317`; the dev collector exposes Prometheus metrics on
`http://localhost:9464/metrics`. Without a collector running, set `OTEL_SDK_DISABLED=true` to avoid
exporter retry warnings.

## Full stack

    cp deploy/.env.example deploy/.env
    cp deploy/env/gateway.env.example deploy/env/gateway.env
    # edit deploy/env/gateway.env and set BOT_TOKEN
    just deploy

Logs: `docker compose -f deploy/compose/compose.yml logs -f gateway`.

## Configuration and secrets

- `deploy/config/boot.settings.yml` is non-secret and mounted read-only.
- `BOT_TOKEN` comes from the environment (`${BOT_TOKEN}` in the template).
- Never commit `deploy/.env` or `deploy/env/*.env`.

## Observability

- Metrics/traces go to the collector at `collector:4317` when `OTEL_*=...` is set.
- The collector exposes Prometheus text on `:9464` inside the compose network.
- No dashboard or database is deployed yet.