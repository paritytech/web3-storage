# storage-cli

Operator CLI for [scalable Web3 storage](../../../README.md). It consolidates the
on-chain and off-chain storage operations that were previously scattered across
`clients/storage/examples/*` and ad-hoc scripts into a single ergonomic binary,
built on top of the [`storage-client`](../../../clients/storage) SDK.

## Usage

```bash
cargo run -p storage-cli -- --help
cargo run -p storage-cli -- provider --help
cargo run -p storage-cli -- stress-test upload --help
```

### Global flags

| Flag                   | Default                 | Env            | Description                                        |
| ---------------------- | ----------------------- | -------------- | -------------------------------------------------- |
| `--chain-rpc <URL>`    | `ws://127.0.0.1:2222`   | `CHAIN_RPC`    | Parachain RPC WebSocket endpoint.                  |
| `--provider-url <URL>` | `http://127.0.0.1:3333` | `PROVIDER_URL` | Provider node HTTP endpoint.                       |
| `--output <FORMAT>`    | `text`                  |                | Metrics summary format: `text` or `json`.          |

Each command takes the secret of the account it signs as, named after the
account's role: `--provider-suri`/`--provider-keyfile` or
`--client-suri`/`--client-keyfile`. Exactly one of each pair is required. A
keyfile is the JSON file `provider generate-key` writes, or a file whose
contents are the SURI. It must not be group- or world-readable.

## `provider`

Manages a provider's on-chain registration with the `--provider-suri`/`--provider-keyfile` account.
Each chain action submits one signed transaction, waits for it to be final and exits.
The account is the same identity the provider node runs with (`storage-provider-node --keyfile`).

```bash
storage-cli provider generate-key --provider-keyfile ./provider.json
storage-cli provider register --provider-keyfile ./provider.json --multiaddr /ip4/1.2.3.4/tcp/3333
storage-cli provider update-settings --provider-keyfile ./provider.json --price-per-byte 7 --max-capacity 1073741824
storage-cli provider deregister --provider-keyfile ./provider.json
```

| Action            | Description                                                                                                   |
| ----------------- | ------------------------------------------------------------------------------------------------------------- |
| `generate-key`    | Create a new secret in `--provider-keyfile` and print, as JSON, the account it derives. Never overwrites an existing file. |
| `generate-config` | Write the provider config file, and its keyfile when missing. See [below](#run-the-provider-node-from-a-config-file). |
| `run`             | Start `storage-provider-node` with the flags in the config file. |
| `register`        | Register the account as a provider with `--multiaddr` and `--stake` (default: the 1000-token minimum stake of the bundled runtimes). |
| `update-settings` | Change the given settings; every other setting keeps its on-chain value. A no-op submits nothing.            |
| `deregister`      | Deregister the provider and release its stake. The chain rejects it while the provider has agreements or pending challenges. |

`generate-key --key-scheme <SCHEME>` selects the scheme of the provider's signing key: `sr25519` (default), `ed25519`, `ecdsa` or `eth`.
The keyfile records it as `keyScheme`. `register` puts the key of that scheme on chain and the provider node signs with it, so neither needs a scheme flag.
With a keyfile that records no `keyScheme` (a plain seed file, `subkey` JSON) or with `--provider-suri`, pass `--key-scheme` to `register` and to the node; the default is `sr25519`.
A `--key-scheme` that differs from the keyfile's `keyScheme` is an error.
The extrinsics are always signed by the sr25519 account.

The provider node can start before or after registration.
If it starts after, it reads the registration when it connects and can sign terms on its first request.

`generate-key` writes the keyfile with owner-only permissions.
Its address uses the chain's SS58 prefix, read from `--chain-rpc`; when the chain is unreachable the generic prefix 42 is used and reported.
The file is JSON with the field names `subkey generate --output-type json` uses, plus `keyScheme`. `publicKey` is the signing key of that scheme, the key `register` puts on chain:

```json
{
  "accountId": "0x...",
  "keyScheme": "sr25519",
  "publicKey": "0x...",
  "secretPhrase": "<12-word BIP39 mnemonic>",
  "ss58Address": "1...",
  "ss58Prefix": 0
}
```

`register`, `update-settings` and `deregister` read the provider's on-chain record first. In these cases they fail without submitting, so the operator pays no fee:

- `register`: the account is already registered.
- `update-settings`: the account is not registered, or the new settings fail a check, for example a `max_capacity` the stake cannot back.
- `deregister`: the account is not registered, or the provider has committed bytes.

The chain checks everything else, for example the minimum stake of `register`.

### Run the provider node from a config file

Two more actions start a provider node without a long command line. The files live in `~/.capacity`:
`provider.toml`, `provider-key.json` and `provider-data/`.

```bash
storage-cli provider generate-config --public-multiaddr /ip4/1.2.3.4/tcp/3333   # writes ~/.capacity/provider.toml and ~/.capacity/provider-key.json
storage-cli provider register   # reads chain_rpc, keyfile and public_multiaddr from the file
storage-cli provider run        # starts storage-provider-node from the file
```

Both take a file path to use another file, for example for a second provider on one machine.

`generate-config [FILE]` writes the file from [`config-template.toml`](src/provider/config-template.toml) and does not overwrite an existing file.
`--chain-rpc` (global), `--keyfile`, `--storage-path`, `--bind-addr` and `--public-multiaddr` set the five values it fills.
Every other key is commented at the node's default.
A `.json` file name writes JSON, which has only the filled keys.
It creates a missing `~/.capacity` with mode 0700.
If the keyfile does not exist, it creates it the way `generate-key` does (`--key-scheme`, `--words`); an existing keyfile is not changed.

`run [FILE]` reads the file, prints the node command, and replaces itself with the node (on Windows it waits for the node and exits with its status).
The node's working directory is the file's directory.

- **Keys.** The file follows the zombienet layout: tables only group keys. Each key outside `[settings]` is the snake_case name of a node flag, and `run` passes it as that flag: `chain_rpc = "ws://..."` becomes `--chain-rpc=ws://...`. A `true` value passes the bare flag, `false` passes nothing, and a list passes comma-separated values. A key set in the file takes precedence over the node's environment variable for that flag; a key left out falls back to it, and so does a `false` value, which passes nothing. The node checks every value and rejects an unknown flag.
- **Duplicates.** A key that appears twice, in one table or in two, stops `run` and names the key.
- **Variables.** `{{VAR}}` in a value is the environment variable `VAR`. An unset `VAR` stops `run` and names it.
- **Paths.** A leading `~/` in a value is the home directory. Other relative paths are relative to the file's directory.
- **Node binary.** `command` in `[settings]` (a path, or a name), else `storage-provider-node` next to `storage-cli`, else in `PATH`.

#### Account commands read the file too

`register`, `update-settings` and `deregister` read four keys from the file, so a provider that ran `generate-config` needs no flags:

| Key | Used as | Flag that overrides it |
|---|---|---|
| `chain_rpc` | the chain URL | `--chain-rpc`, `CHAIN_RPC` |
| `keyfile` | the signing account | `--provider-suri`, `--provider-keyfile` |
| `key_scheme` (`register`) | the key scheme to register | `--key-scheme` |
| `public_multiaddr` (`register`) | the address to register | `--multiaddr`, `PUBLIC_MULTIADDR` |

```bash
storage-cli provider register                    # reads ~/.capacity/provider.toml
storage-cli provider update-settings --price-per-byte 7
storage-cli provider deregister --config ./second-provider.toml
```

They read `~/.capacity/provider.toml` when it exists, or the file of `--config FILE`, which must exist.
A default file that fails to parse is ignored with a warning on stderr; a file named with `--config` that fails stops the command. `key_scheme` applies only when the file's `keyfile` is the account, not with `--provider-suri` or `--provider-keyfile`.
Values expand like `run` expands them (`{{VAR}}`, `~/`, paths relative to the file); only these four keys are read, and the commands print the values they took from the file on stderr.
`register` still fails when neither `--multiaddr` nor `public_multiaddr` gives an address, and a command with no account fails when neither a flag nor `keyfile` names one.
The node never registers itself: these commands do.

## `stress-test upload`

Drives configurable upload load against a provider: `--users` simulated clients
each performing `--uploads-per-user` uploads, with either axis run sequentially
or in parallel. Targets buckets the client account already has a storage agreement with
the given provider for, or buckets the run prepares itself with
`--prepare-buckets`.

```bash
cargo run -p storage-cli -- \
  stress-test upload \
  --client-suri //Bob \
  --provider-account <PROVIDER_SS58> \
  --prepare-buckets 2 \
  --users 10 \
  --uploads-per-user 5 \
  --payload-size 1048576 \
  --parallel-uploads
```

| Param                        | Default            | Description                                                |
| ---------------------------- | ------------------ | ---------------------------------------------------------- |
| `--client-suri <SURI>`       | —                  | Secret URI of the client account, e.g. `//Bob`.            |
| `--client-keyfile <FILE>`    | —                  | File with the client account's SURI, or a JSON keyfile.    |
| `--provider-account <ACCOUNT>` | required         | Public account of the provider (SS58 or `0x`-hex) whose agreements select the target buckets. |
| `--max-buckets-to-write <N>` | all buckets        | Cap the number of buckets written to (must be `>= 1`).     |
| `--users <N>`                | `1`                | Number of simulated users, each with its own client.       |
| `--uploads-per-user <X>`     | `1`                | Number of uploads each user performs.                      |
| `--payload-size <BYTES>`     | `524288` (0.5 MiB) | Exact size of each randomly-generated payload.             |
| `--parallel-users`           | off (sequential)   | Run users in parallel.                                     |
| `--parallel-uploads`         | off (sequential)   | Run each user's uploads in parallel.                       |
| `--max-concurrency <N>`      | `0` (unbounded)    | Cap total in-flight uploads across all users.              |
| `--prepare-buckets <N>`      | `0` (off)          | Open `N` fresh buckets with a primary agreement to `--provider-account` before the run. |
| `--prepare-max-bytes <BYTES>`| per-bucket load + 10% | Quota negotiated per prepared bucket. Rejected if below what the run writes to one bucket. |
| `--prepare-duration <BLOCKS>`| `100`              | Agreement duration for prepared buckets, in anchor blocks. |
| `--prepare-price-per-byte <P>`| `1`               | Price per byte per block the run accepts. The provider rejects lower offers and signs at its listed price. |
| `--bucket-source <MODE>`     | `create` if preparing, else `discover` | `discover`: existing buckets only. `create`: prepared buckets only. `auto`: existing first, prepare the shortfall up to `--prepare-buckets`. |

Total uploads is `users × uploads-per-user`. The two `--parallel-*` flags are
independent axes: `--parallel-users` alone runs each user's uploads in sequence
but the users concurrently, `--parallel-uploads` alone does the reverse, and both
together maximise concurrency (bounded by `--max-concurrency` if set).

**Behavior**

1. Derives the client account from `--client-suri`/`--client-keyfile`. This
   account signs the `Authorization` header on every provider request, so it
   must be a member of the buckets written to. Unless `--bucket-source create`,
   reads its buckets from chain (`MemberBuckets[account]`) and keeps those with a
   `StorageAgreements[bucket][provider]` entry for `--provider-account`.
2. With `--prepare-buckets N`, negotiates terms with the provider node
   (`POST /negotiate`) and redeems them on-chain (`create_bucket_with_primary`)
   once per bucket, the same path as the SDK's `complete_workflow` example.
   Preparation runs before the measurement clock starts and never appears in the
   throughput or latency numbers. A preparation failure exits non-zero with no
   metrics summary.
3. If the resulting target set is empty, it exits with an error.
4. Runs the configured load over the provider's HTTP API, assigning each upload a
   target bucket round-robin so writes spread evenly across the selected buckets.

`--max-buckets-to-write` is applied before preparation: in `create` mode it must
be at least `--prepare-buckets`, so no bucket is opened and then never written.

### Output

Progress goes to stderr. stdout carries the preparation report (text mode) and
the metrics summary, so `--output json` stays parseable when piped.

```
preparation: 2 bucket(s) created in 14.210s
  buckets:    #17, #18
  agreement:  28835840 bytes x 100 blocks at 1 per byte-block
upload results: 50 total, 50 ok, 0 failed
  data:       50.00 MiB uploaded in 0.050s
  throughput: 1003.46 MiB/s, 1003.5 uploads/s
  latency:    min 0.031s / avg 0.040s / max 0.048s
  percentile: p50 0.040s / p95 0.048s / p99 0.048s
```

`--output json` emits one object: `preparation` (`null` when nothing was
prepared; otherwise `buckets`, `max_bytes`, `duration`, `price_per_byte` as a
decimal string, `elapsed_secs`) and `results`, an array of summary objects with
the fields `operation`, `total`, `ok`, `failed`, `bytes_ok`, `elapsed_secs`,
`throughput_bytes_per_sec`, `throughput_ops_per_sec`,
`latency_{min,avg,max,p50,p95,p99}_secs` and `sample_errors`. The figures in
`results` cover the upload phase only.

Per-upload failures are folded into the metrics rather than aborting the run. The
command exits non-zero on setup failures (bad provider, chain unreachable, no
target buckets, preparation errors) and when every operation of a scenario
failed; a run with some failures still exits zero, so check `failed` in the
summary.

### Required on-chain setup

The provider must be registered on-chain and its node running (`just start-chain`,
`just register-provider`, `just start-provider`).
Buckets and agreements either exist already (default `discover` mode) or the run
opens them with `--prepare-buckets N`. The client account pays for the prepared
agreements at the provider's listed price.

## Limitations

- **Agreement expiry is not checked.** A bucket is selected based on the presence
  of a `StorageAgreements[bucket][provider]` entry; expired-but-not-yet-cleared
  agreements are treated as matches.
