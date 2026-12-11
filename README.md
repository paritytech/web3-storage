# Scalable Web3 Storage

> [!WARNING]
> This is a prototype/proof-of-concept. It has **not been audited**, is under active development, and is not production-ready. Use at your own risk.

A decentralized storage system built on Substrate with game-theoretic guarantees. Storage providers lock stake and face slashing for data loss, while the chain acts as a credible threat rather than the hot path.

[![License: GPL-3.0-only](https://img.shields.io/badge/License-GPL--3.0--only-blue.svg)](LICENSE-GPL3)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE-APACHE2)
[![Security: unaudited](https://img.shields.io/badge/security-unaudited-red.svg)](https://github.com/paritytech/web3-storage/security)
[![Status: prototype](https://img.shields.io/badge/status-experimental-yellow.svg)](#)
[![Substrate](https://img.shields.io/badge/built%20with-Substrate-green.svg)](#)

## What It Does

- **Storage providers** register with stake and offer storage services
- **Clients** create buckets and upload data off-chain
- **Storage agreements** bind providers to store data for agreed durations
- **Challenges** enforce accountability through slashing

Normal operations (reads, writes) happen off-chain. The chain is only touched for setup, checkpoints, and disputes.

## Quick Start

Get running in 5 minutes:

```bash
# Install just (command runner)
cargo install just

# One-time setup: downloads binaries + builds everything
just setup

# Start blockchain network + provider node
just start-chain     # Terminal 1
just start-provider  # Terminal 2

# Terminal 2:
# Setup (register provider, create bucket, establish agreement)
# Upload test data + challenge
just demo
```

**That's it!** Your local network is running with a provider ready to accept data.

### What Just Did

- Downloaded: `polkadot`, `polkadot-omni-node`, `zombienet`, `chain-spec-builder`
- Built: runtime, pallet, provider node, client SDK
- Started: Relay chain (2 validators) + Parachain (1 collator) + Provider node

### Next Steps

1. **`just demo`** drives the full storage happy path against an already-running
   chain + provider: registers a provider, creates a bucket, opens an agreement,
   uploads data, fires two challenges, and asserts the provider defends both.
   This is also what CI runs. It does **not** start the chain or provider for
   you — keep `just start-chain` and `just start-provider` running in two other
   terminals first.

2. **Inspect chain health**: `bash scripts/check-chain.sh` (relay + parachain
   status), `just health` (provider node health), `just stats` (local provider's storage
   totals, from its metrics).

3. **Build something on top**: see [Client Documentation](./clients/storage/README.md)
   for the storage SDK, or [`FILE_SYSTEM_QUICKSTART.md`](./docs/getting-started/FILE_SYSTEM_QUICKSTART.md)
   for the file system.

## File System

> [!NOTE]
> **Layer 1 design is under triage.** Its design/implementation notes have been
> split into a draft — [`docs/drafts/L1_design_implementation.md`](./docs/drafts/L1_design_implementation.md) —
> pending a decision on the layered architecture (what belongs on-chain vs.
> provider-only). See [#51](https://github.com/paritytech/web3-storage/issues/51).

The file system stores a directory tree in one bucket. Directories
and file manifests are blobs, each addressed by its CID (the blob's
`data_root`), and the bucket's last MMR leaf is the CID of the root
directory. The client verifies every blob against its CID and the root
against the provider's MMR commitment. The provider only serves its blob
routes and does not parse the tree. The same tree also serves S3-style
objects: the key `a/b.txt` is the file `/a/b.txt`.

- Rust: [`clients/storage-formats`](./clients/storage-formats/README.md)
  (tree and S3 view), blob format in its `format` module.
- TypeScript: `@web3-storage/storage-formats` (`packages/storage-formats`),
  the Rust crate compiled to wasm, opened per bucket with
  `Web3Storage.drive` and `Web3Storage.objects` from
  [`@web3-storage/sdk`](./packages/sdk/README.md).

### Quick Start with File System

```bash
# In separate terminals:
just start-chain            # Terminal 1: relay + parachain
just start-provider         # Terminal 2: provider node

# Then run the file system and S3 objects demo:
just file-system-demo       # Terminal 3
```

### File System Commands

```bash
cargo test -p storage-formats  # Unit and integration tests
just file-system-demo          # Demo against a running chain + provider
```

**Complete guide**: [FILE_SYSTEM_QUICKSTART.md](./docs/getting-started/FILE_SYSTEM_QUICKSTART.md)

### When to use the file system or the storage client

**Use the file system** if you:
- Want files and directories, or S3-style objects, in a bucket
- Are building a general-purpose file storage app

**Use the storage client directly** if you:
- Need full control over storage operations
- Are building custom storage logic
- Want to implement your own data structures
- Need direct access to buckets and agreements

## Common Commands

```bash
# General
just --list                  # Show all available commands
just build                   # Build the project
just setup                   # One-time: download binaries + build everything

# Infrastructure
just start-chain             # Start relay + parachain
just start-provider          # Start provider node
just health                  # Check provider health
just stats                   # Local provider's storage totals, from its metrics

# End-to-end demos (require chain + provider running)
just demo                    # Storage PAPI demo: setup, upload, 2 challenges
just file-system-demo        # File system and S3 objects demo

# Tests
cargo test --workspace       # All unit + integration tests
cargo test -p storage-formats  # File system and S3 objects
```

## Documentation

📚 **[Full Documentation](./docs/README.md)** - Complete documentation index

### Quick Links

| Document | Description |
|----------|-------------|
| **[Quick Start](./docs/getting-started/FILE_SYSTEM_QUICKSTART.md)** | **Three-terminal setup: chain, provider, demo (recommended)** |
| API reference | Pallet rustdoc: `cargo doc --workspace --no-deps --open`. The same text ships in the runtime metadata, so PAPI/subxt IDE hover and polkadot.js Apps show it too |
| [Architecture Design](./docs/design/scalable-web3-storage.md) | System design, economics, common concerns |
| [Implementation Details](./docs/design/scalable-web3-storage-implementation.md) | Technical specs |
| [Photos dApp](./user-interfaces/photos/README.md) | Example photo-storage dApp — file system + a custom contract ([design](./user-interfaces/photos/DESIGN.md)) |

## Architecture

Two types of nodes work together:

```
┌──────────────────────────┐     ┌──────────────────────────┐
│   BLOCKCHAIN LAYER       │     │    STORAGE LAYER         │
│                          │     │                          │
│  Parachain Node          │────▶│  Provider Node           │
│  (Polkadot Omni Node)    │ RPC │  (HTTP Server)           │
│                          │     │                          │
│  • Stake & registration  │     │  • Data storage          │
│  • Agreements            │     │  • MMR commitments       │
│  • Checkpoints           │     │  • Chunk serving         │
│  • Challenges/slashing   │     │  • Replica sync          │
└──────────────────────────┘     └──────────────────────────┘
      Infrequent                        Hot path
   (setup, disputes)               (all data operations)
```

### Two Nodes, Two Purposes

| Node | Purpose | Run by |
|------|---------|--------|
| **Parachain Node** (Omni Node + Runtime) | Blockchain consensus, state transitions, finality | Collators (parachain validators) |
| **Provider Node** (HTTP Server) | Store actual data, serve clients, respond to challenges | Storage providers |

**Storage providers run both nodes:**
- Parachain node: Participates in blockchain consensus
- Provider node: Handles actual data storage/serving

## Project Structure

```
web3-storage/
├── crates/
│   ├── pallets/            # FRAME pallet: storage-provider
│   │                       #   with a precompiles/ subfolder (pallet_revive precompile)
│   ├── primitives/         # Shared types between the runtime and storage-provider-node
│   ├── providers/          # Provider-node library crates
│   ├── storage-subxt/      # Static subxt runtime bindings
│   └── utils/              # Ultility crates
├── runtimes/               # Parachain runtimes: web3-storage-local, web3-storage-paseo
├── provider-node/          # Off-chain provider binary
├── clients/                # Rust client SDKs: storage, storage-formats with S3 view
├── packages/               # JS/TS workspace: @web3-storage/{core,storage,storage-formats,papi,sdk}
├── user-interfaces/        # Web apps: landing, explorer, drive-ui, provider, s3-ui, photos, shared
├── examples/               # contracts/ (Solidity dApps), papi/ (end-to-end PAPI demos)
├── scripts/                # Helper scripts (chain spec, health checks, smoke test)
├── chain-specs/            # Chain specification files
├── zombienet/              # Local relay+parachain network configs (zombienet-parachain-local.toml, storage-paseo-local.toml)
└── docs/                   # getting-started, design (review-gated), drafts
```

## Development

### Prerequisites

- Rust toolchain: 
   ```toml
   channel = "1.93.0"
   targets = ["wasm32v1-none"]
   components = ["clippy", "rust-src", "rustfmt"]
   ```
- Cargo

### Build

```bash
# Build everything
cargo build --release

# Or use just
just build
```

### Testing

```bash
# Unit tests
cargo test

# Integration tests with running system
just start-chain            # Terminal 1
just start-provider         # Terminal 2
just demo  # Terminal 3
```

### Provider Node Configuration

The provider node requires `--keyfile <FILE>`: a file with the seed of the
provider's account. It uses environment variables for the rest of its
configuration:

| Variable | Description | Default |
|----------|-------------|---------|
| `CHAIN_RPC` | Parachain WebSocket RPC endpoint | `ws://127.0.0.1:2222` |
| `BIND_ADDR` | HTTP server bind address | `0.0.0.0:3333` |
| `PROMETHEUS_PORT` | Prometheus `/metrics` port (separate listener, localhost unless `PROMETHEUS_EXTERNAL`) | `9620` |
| `PROMETHEUS_EXTERNAL` | Serve `/metrics` on all interfaces | `false` |
| `NO_PROMETHEUS` | Do not serve `/metrics` | `false` |
| `STORAGE_PATH` | Directory for the chunks and the MMR state | `./provider-data` |
| `RUST_LOG` | Log level configuration. HTTP handlers log under `provider_http`, the rest of the node under `storage_provider_node` | `storage_provider_node=debug,provider_http=debug,tower_http=debug` |

## Example: Basic Upload Flow

```rust
use storage_client::{ChunkingStrategy, Signer, StorageUserClient};

// Connect to provider
let client = StorageUserClient::new(config, Signer::from_seed("//Alice")?)?;

// Upload data (off-chain)
let data = b"Hello, decentralized storage!";
let data_root = client.upload(bucket_id, data, ChunkingStrategy::default()).await?;

// Verify upload
let downloaded = client.download(bucket_id, &data_root, data.len() as u64, 0, data.len() as u64).await?;
assert_eq!(data, downloaded);
```

See [Client README](./clients/storage/README.md) for complete examples.

## Key Features

- **Off-chain storage**: All data operations happen off-chain via HTTP
- **On-chain accountability**: Stake-based provider registration with slashing
- **Content-addressed**: All data is blake2-256 content-addressed
- **MMR commitments**: Merkle Mountain Range for efficient proofs
- **Challenge mechanism**: Anyone can challenge providers to prove data possession
- **Replica support**: Primary providers can sync to replica providers
- **Flexible agreements**: Customizable duration, capacity, pricing per provider

## Workflow

1. **Provider Setup (on-chain)**
   - Provider registers with stake
   - Provider configures settings (pricing, duration limits)

2. **Bucket Creation (on-chain)**
   - Client creates bucket
   - Client adds members (writers, readers)
   - Client requests storage agreement with provider
   - Provider accepts agreement

3. **Data Storage (off-chain)**
   - Client uploads chunks to provider via HTTP
   - Provider stores and builds MMR commitment
   - Provider signs commitment

4. **Checkpoint (on-chain)**
   - Client submits checkpoint with provider signatures
   - Providers become liable for committed data

5. **Verification (off-chain)**
   - Client spot-checks random chunks periodically
   - Client verifies data integrity via hashes

6. **Dispute (on-chain, rare)**
   - If provider fails to serve data, client challenges
   - Provider must respond with proof or be slashed

## Deployment

For local dev, follow the [Quick Start](./docs/getting-started/FILE_SYSTEM_QUICKSTART.md). For testnet/production, no canonical guide exists yet — see `chain-specs/` and `zombienet/zombienet-parachain-local.toml` for current local network shape.

## Contributing

See [CONTRIBUTING.md](./CONTRIBUTING.md) for setup instructions, PR process,
code style, and licensing details.

## Security

The security policy for this project is governed by the
[paritytech organization-level security policy](https://github.com/paritytech/.github/blob/master/SECURITY.md).
If you discover a vulnerability, please follow the responsible disclosure process described there.

## License

This project is dual-licensed:

- **Runtime, provider node, and user-interface applications** are licensed under
  [GPL-3.0-only](LICENSE-GPL3).
- **Pallets, primitives, client SDKs, and shared libraries** are licensed under
  [Apache-2.0](LICENSE-APACHE2).

Each crate and package declares its applicable license in its `Cargo.toml` or
`package.json`. See the individual LICENSE files at the repository root for the
full license texts.
