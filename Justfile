default:
    @just --list

check:
    cargo check --workspace --all-targets

test:
    cargo nextest run

lint:
    cargo clippy --workspace --all-targets

fmt:
    cargo fmt --all

run-gateway:
    cargo run -p bot-gateway

dev-infra:
    docker compose -f deploy/compose/compose.dev.yml up -d

dev-infra-down:
    docker compose -f deploy/compose/compose.dev.yml down

build-images:
    ./deploy/scripts/build-images.sh

deploy:
    ./deploy/scripts/deploy.sh

logs:
    docker compose -f deploy/compose/compose.yml logs -f gateway