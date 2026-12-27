// SPDX-License-Identifier: Apache-2.0

//! `provider` subcommand: provider management from the command line, backed
//! by the `provider` module over the SDK's chain client.

use std::path::{Path, PathBuf};

use crate::provider::{config, ProviderManager};
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use provider_types::{KeyScheme, ProviderKeypair};
use sp_core::crypto::{Ss58AddressFormat, Ss58Codec};
use storage_client::substrate::SubstrateClient;
use storage_client::{ProviderClient, ProviderSettings, Signer};

use crate::cli::GlobalArgs;
use crate::common::{build_config, ProviderKey};
use crate::provider::GENERIC_SS58_PREFIX;

/// Stake locked at registration by default: `MinProviderStake` of the
/// bundled runtimes (1000 tokens at 12 decimals).
pub const MIN_PROVIDER_STAKE: u128 = 1_000_000_000_000_000;

/// `storage-cli provider`: one signed provider management transaction, then
/// exit. The account is `--provider-suri`, `--provider-keyfile` or the config
/// file's `keyfile`.
#[derive(Debug, Subcommand)]
pub enum ProviderAction {
    /// Create a new secret in `--provider-keyfile` and print, as JSON, the
    /// account it derives. Fails if the file exists. Reads the chain's SS58
    /// prefix from `--chain-rpc` for the address; when the chain is
    /// unreachable the generic prefix 42 is used and reported in the output.
    GenerateKey {
        /// Path of the keyfile to create.
        #[arg(long, value_name = "FILE")]
        provider_keyfile: PathBuf,

        /// Scheme of the provider's signing key. The keyfile records it;
        /// `register` and the provider node read it from the keyfile.
        #[arg(long, value_enum, value_name = "SCHEME", default_value_t = KeyScheme::Sr25519)]
        key_scheme: KeyScheme,

        /// Mnemonic length in words.
        #[arg(
            long,
            value_name = "COUNT",
            default_value_t = crate::provider::DEFAULT_MNEMONIC_WORDS,
            value_parser = mnemonic_word_count
        )]
        words: usize,
    },

    /// Write the provider config file, and the keyfile it names when that
    /// file is missing. Never overwrites a file.
    GenerateConfig(GenerateConfigArgs),

    /// Start `storage-provider-node` with the flags in the provider config
    /// file. Replaces this process with the node on Unix.
    Run {
        /// Config file; `~/.capacity/provider.toml` when omitted.
        #[arg(value_name = "FILE")]
        file: Option<PathBuf>,
    },

    /// Register the account as a provider.
    Register(RegisterArgs),

    /// Change the provider's settings. Only the given flags change; every
    /// other setting keeps its on-chain value.
    UpdateSettings(UpdateSettingsArgs),

    /// Deregister the provider. The chain releases the stake in the same
    /// call.
    Deregister {
        #[command(flatten)]
        provider: ProviderKey,

        #[command(flatten)]
        config: ConfigFile,
    },
}

/// The provider config file that `register`, `update-settings` and
/// `deregister` read `chain_rpc`, `keyfile`, `key_scheme` and
/// `public_multiaddr` from. A flag, or `CHAIN_RPC` or `PUBLIC_MULTIADDR`,
/// overrides the file's value.
#[derive(Debug, Args)]
pub struct ConfigFile {
    /// Provider config file to read. Defaults to `~/.capacity/provider.toml`,
    /// which is skipped when it does not exist; a file named here must exist.
    #[arg(long = "config", value_name = "FILE")]
    pub config: Option<PathBuf>,
}

/// Arguments of `provider generate-config`. The chain RPC URL is the global
/// `--chain-rpc`.
#[derive(Debug, Args)]
pub struct GenerateConfigArgs {
    /// Config file to write: TOML, or JSON for a `.json` name. Defaults to
    /// `~/.capacity/provider.toml`. A missing `~/.capacity` is created with
    /// mode 0700.
    #[arg(value_name = "FILE")]
    pub file: Option<PathBuf>,

    /// Keyfile the node signs with. Written to the file as given; a leading
    /// `~/` is the home directory and a relative path is relative to the
    /// config file. Created with `generate-key`'s code when it does not
    /// exist; an existing file is not changed.
    #[arg(long, value_name = "FILE", default_value = config::DEFAULT_KEYFILE)]
    pub keyfile: String,

    /// Directory of the node's data.
    #[arg(long, value_name = "DIR", default_value = config::DEFAULT_STORAGE_PATH)]
    pub storage_path: String,

    /// Address the node's HTTP server binds to.
    #[arg(long, value_name = "ADDR", default_value = config::DEFAULT_BIND_ADDR)]
    pub bind_addr: String,

    /// Public multiaddr the node advertises on chain.
    #[arg(long, value_name = "MULTIADDR")]
    pub public_multiaddr: Option<String>,

    /// Scheme of the key in a keyfile that this command creates.
    #[arg(long, value_enum, value_name = "SCHEME", default_value_t = KeyScheme::Sr25519)]
    pub key_scheme: KeyScheme,

    /// Mnemonic length in words of a keyfile that this command creates.
    #[arg(
        long,
        value_name = "COUNT",
        default_value_t = crate::provider::DEFAULT_MNEMONIC_WORDS,
        value_parser = mnemonic_word_count
    )]
    pub words: usize,
}

/// Flags of `provider register`.
#[derive(Debug, Args)]
pub struct RegisterArgs {
    #[command(flatten)]
    pub provider: ProviderKey,

    #[command(flatten)]
    pub config: ConfigFile,

    /// Network address clients connect to, e.g.
    /// `/ip4/1.2.3.4/tcp/3333` or
    /// `/dns4/example.com/tcp/443/tls/http/http-path/web3-storage-provider`.
    /// Required unless the config file sets `public_multiaddr`.
    #[arg(long, value_name = "MULTIADDR", env = "PUBLIC_MULTIADDR")]
    pub multiaddr: Option<String>,

    /// Stake to lock, in the chain's smallest unit. Must be at least the
    /// chain's minimum provider stake.
    #[arg(long, value_name = "AMOUNT", default_value_t = MIN_PROVIDER_STAKE)]
    pub stake: u128,

    /// Scheme of the signing key to register as the on-chain `public_key`.
    /// Defaults to the `keyScheme` of a JSON keyfile, else sr25519. A value
    /// that differs from the keyfile's `keyScheme` is an error. The config
    /// file's `key_scheme` applies when this flag is absent. The provider
    /// node must sign with the same scheme. The extrinsics are always signed
    /// by the sr25519 account.
    #[arg(long, value_enum, value_name = "SCHEME")]
    pub key_scheme: Option<KeyScheme>,
}

/// Flags of `provider update-settings`.
#[derive(Debug, Args)]
pub struct UpdateSettingsArgs {
    #[command(flatten)]
    pub provider: ProviderKey,

    #[command(flatten)]
    pub config: ConfigFile,

    #[command(flatten)]
    pub settings: SettingsUpdateArgs,
}

/// `--words` of `provider generate-key`: one of the BIP39 word counts.
fn mnemonic_word_count(value: &str) -> Result<usize, String> {
    let counts = crate::provider::MNEMONIC_WORD_COUNTS;
    match value.parse::<usize>() {
        Ok(words) if counts.contains(&words) => Ok(words),
        _ => Err(format!(
            "must be one of {}",
            counts.map(|c| c.to_string()).join(", ")
        )),
    }
}

/// Flags of `provider update-settings`; each one is optional.
#[derive(Debug, Default, Args)]
pub struct SettingsUpdateArgs {
    /// Shortest agreement duration, in anchor blocks, to accept. The chain
    /// counts blocks in `u32`.
    #[arg(long, value_name = "BLOCKS")]
    pub min_duration: Option<u32>,

    /// Longest agreement duration, in anchor blocks, to accept. The chain
    /// counts blocks in `u32`.
    #[arg(long, value_name = "BLOCKS")]
    pub max_duration: Option<u32>,

    /// Price per byte per anchor block, in the chain's smallest unit.
    #[arg(long, value_name = "AMOUNT")]
    pub price_per_byte: Option<u128>,

    /// Whether to accept new primary agreements.
    #[arg(long, value_name = "BOOL")]
    pub accepting_primary: Option<bool>,

    /// Price per confirmed replica sync, in the chain's smallest unit.
    /// Setting it makes the provider accept replica agreements.
    #[arg(long, value_name = "AMOUNT", conflicts_with = "no_replicas")]
    pub replica_sync_price: Option<u128>,

    /// Stop accepting replica agreements.
    #[arg(long)]
    pub no_replicas: bool,

    /// Whether to accept extensions of existing agreements.
    #[arg(long, value_name = "BOOL")]
    pub accepting_extensions: Option<bool>,

    /// Capacity limit in bytes; 0 means unlimited.
    #[arg(long, value_name = "BYTES")]
    pub max_capacity: Option<u64>,

    /// Smallest agreement size in bytes to accept; 0 means no minimum.
    #[arg(long, value_name = "BYTES")]
    pub min_agreement_bytes: Option<u64>,
}

impl SettingsUpdateArgs {
    /// `current` with the value of every flag that is set.
    pub fn apply(&self, current: &ProviderSettings) -> ProviderSettings {
        ProviderSettings {
            min_duration: self.min_duration.unwrap_or(current.min_duration),
            max_duration: self.max_duration.unwrap_or(current.max_duration),
            price_per_byte: self.price_per_byte.unwrap_or(current.price_per_byte),
            accepting_primary: self.accepting_primary.unwrap_or(current.accepting_primary),
            replica_sync_price: if self.no_replicas {
                None
            } else {
                self.replica_sync_price.or(current.replica_sync_price)
            },
            accepting_extensions: self
                .accepting_extensions
                .unwrap_or(current.accepting_extensions),
            max_capacity: self.max_capacity.unwrap_or(current.max_capacity),
            min_agreement_bytes: self
                .min_agreement_bytes
                .unwrap_or(current.min_agreement_bytes),
        }
    }
}

/// Run one provider action and print the outcome.
pub async fn run(global: &GlobalArgs, action: ProviderAction) -> Result<()> {
    match action {
        ProviderAction::GenerateKey {
            provider_keyfile,
            key_scheme,
            words,
        } => {
            let ss58_prefix = ss58_prefix_or_generic(global).await?;
            let output = generate_key(&provider_keyfile, key_scheme, words, ss58_prefix)?;
            println!("{}", serde_json::to_string_pretty(&output)?);
        }
        ProviderAction::GenerateConfig(args) => {
            let home = config::home_dir()?;
            let file = args
                .file
                .clone()
                .unwrap_or_else(|| config::default_config_path(&home));
            let fill = config::Fill {
                chain_rpc: global.chain_rpc.clone(),
                keyfile: args.keyfile.clone(),
                storage_path: args.storage_path,
                bind_addr: args.bind_addr,
                public_multiaddr: args.public_multiaddr,
            };
            let contents = match config::Format::of(&file) {
                config::Format::Toml => config::render_toml(&fill),
                config::Format::Json => config::render_json(&fill)?,
            };
            let keyfile = config::prepare_generate(&file, &args.keyfile, &home, &|name| {
                std::env::var(name).ok()
            })?;
            if let Some(path) = keyfile {
                let ss58_prefix = ss58_prefix_or_generic(global).await?;
                let output = generate_key(&path, args.key_scheme, args.words, ss58_prefix)?;
                println!("Created keyfile {}", path.display());
                println!("{}", serde_json::to_string_pretty(&output)?);
            }
            config::write_new(&file, &contents)?;
            println!("Wrote {}", file.display());
            println!(
                "Next: fund and register the account (`storage-cli provider register`), then run `storage-cli provider run{}`.",
                if args.file.is_some() { " <FILE>" } else { "" }
            );
        }
        ProviderAction::Run { file } => {
            let home = config::home_dir()?;
            let file = file.unwrap_or_else(|| config::default_config_path(&home));
            run_node(&file, &home)?;
        }
        ProviderAction::Register(RegisterArgs {
            mut provider,
            config,
            multiaddr,
            stake,
            key_scheme,
        }) => {
            let mut file = ConfigValues::load(config.config.as_deref(), global)?;
            let multiaddr = file.fallback("public_multiaddr", multiaddr, |d| {
                d.public_multiaddr.clone()
            });
            // The file's scheme belongs to the file's keyfile, so a flag that
            // names another account leaves it unused.
            let account_by_flag =
                provider.provider_suri.is_some() || provider.provider_keyfile.is_some();
            let key_scheme = match key_scheme {
                Some(scheme) => Some(scheme),
                None if account_by_flag => None,
                None => file.key_scheme()?,
            };
            file.keyfile(&mut provider);
            let multiaddr = multiaddr.ok_or_else(|| {
                anyhow::anyhow!(
                    "no multiaddr: pass --multiaddr or set public_multiaddr in the config file"
                )
            })?;
            let (seed, key_scheme) = provider.signing_key(key_scheme)?;
            let manager = connect(&file.global, &seed).await?;
            let public_key = ProviderKeypair::from_seed(&seed, key_scheme)
                .map_err(anyhow::Error::msg)?
                .public_key_bytes();
            let block_hash = manager
                .register(multiaddr.clone(), public_key, stake)
                .await?;
            println!(
                "Registered provider {} at {multiaddr} with stake {stake}{}",
                manager.account(),
                included_in(&block_hash)
            );
        }
        ProviderAction::UpdateSettings(mut args) => {
            let mut file = ConfigValues::load(args.config.config.as_deref(), global)?;
            file.keyfile(&mut args.provider);
            let manager = connect(&file.global, &args.provider.suri()?).await?;
            let account = manager.account();
            let outcome = manager
                .update_settings(|current| args.settings.apply(current))
                .await?;
            match outcome.block_hash {
                Some(block_hash) => println!(
                    "Updated settings of provider {account}{}",
                    included_in(&block_hash)
                ),
                None => println!("Settings of provider {account} already match; nothing submitted"),
            }
            print_settings(&outcome.settings);
        }
        ProviderAction::Deregister {
            mut provider,
            config,
        } => {
            let mut file = ConfigValues::load(config.config.as_deref(), global)?;
            file.keyfile(&mut provider);
            let manager = connect(&file.global, &provider.suri()?).await?;
            let block_hash = manager.deregister().await?;
            println!(
                "Deregistered provider {}{}; the stake is released.",
                manager.account(),
                included_in(&block_hash)
            );
        }
    }

    Ok(())
}

/// The config file's values for `register`, `update-settings` and
/// `deregister`, applied below the flags.
struct ConfigValues {
    /// The global flags, with `chain_rpc` from the file unless it was given.
    global: GlobalArgs,
    defaults: config::CliDefaults,
    /// The file the values came from, and the keys that took effect.
    source: Option<PathBuf>,
    used: Vec<String>,
}

impl ConfigValues {
    /// Read `file`, or the default config file when `file` is `None` and that
    /// file exists.
    fn load(file: Option<&Path>, global: &GlobalArgs) -> Result<Self> {
        let home = config::home_dir().ok();
        let path = match (file, &home) {
            (Some(file), _) => Some(file.to_path_buf()),
            (None, Some(home)) => Some(config::default_config_path(home)),
            (None, None) => None,
        };
        let mut values = Self {
            global: global.clone(),
            defaults: config::CliDefaults::default(),
            source: None,
            used: Vec::new(),
        };
        let Some(path) = path else {
            return Ok(values);
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && file.is_none() => {
                return Ok(values)
            }
            Err(e) => {
                return Err(e).with_context(|| format!("cannot read {}", path.display()));
            }
        };
        let home = home.unwrap_or_default();
        let read = || -> Result<config::CliDefaults> {
            let settings = config::parse(&text, config::Format::of(&path))?;
            config::cli_defaults(&settings, &config::config_dir(&path)?, &home, &|name| {
                std::env::var(name).ok()
            })
        };
        match read() {
            Ok(defaults) => values.defaults = defaults,
            // A broken default file must not stop commands whose flags give
            // everything; a file named with --config is an error.
            Err(e) if file.is_none() => {
                eprintln!("Ignoring {}: {e:#}", path.display());
                return Ok(values);
            }
            Err(e) => return Err(e.context(format!("in {}", path.display()))),
        }
        if !global.chain_rpc_given {
            if let Some(chain_rpc) = &values.defaults.chain_rpc {
                values.global.chain_rpc = chain_rpc.clone();
                values.used.push(format!("chain_rpc={chain_rpc}"));
            }
        }
        values.source = Some(path);
        Ok(values)
    }

    /// `flag` when set, else the file's value picked by `pick`.
    fn fallback(
        &mut self,
        name: &'static str,
        flag: Option<String>,
        pick: impl Fn(&config::CliDefaults) -> Option<String>,
    ) -> Option<String> {
        flag.or_else(|| {
            let value = pick(&self.defaults);
            if let Some(value) = &value {
                self.used.push(format!("{name}={value}"));
            }
            value
        })
    }

    /// The file's `key_scheme`, parsed as `--key-scheme` is.
    fn key_scheme(&mut self) -> Result<Option<KeyScheme>> {
        let Some(text) = self.defaults.key_scheme.clone() else {
            return Ok(None);
        };
        let scheme = <KeyScheme as clap::ValueEnum>::from_str(&text, true)
            .map_err(|e| anyhow::anyhow!("key `key_scheme` in the config file: {e}"))?;
        self.used.push(format!("key_scheme={text}"));
        Ok(Some(scheme))
    }

    /// Set `provider`'s keyfile from the file unless a flag already names the
    /// account, then report what the file supplied.
    fn keyfile(&mut self, provider: &mut ProviderKey) {
        if provider.provider_suri.is_none() && provider.provider_keyfile.is_none() {
            if let Some(path) = self.defaults.keyfile.clone() {
                self.used.push(format!("keyfile={}", path.display()));
                provider.provider_keyfile = Some(path);
            }
        }
        if let (Some(source), false) = (&self.source, self.used.is_empty()) {
            eprintln!("Using {} from {}", self.used.join(", "), source.display());
        }
    }
}

/// The chain's SS58 prefix, or the generic prefix with a message on stderr
/// when the chain cannot be reached.
async fn ss58_prefix_or_generic(global: &GlobalArgs) -> Result<u16> {
    match SubstrateClient::connect(&global.chain_rpc).await {
        Ok(client) => ss58_prefix(&client).await,
        Err(e) => {
            eprintln!(
                "Cannot read the chain's SS58 prefix ({e}); the address uses prefix {GENERIC_SS58_PREFIX}"
            );
            Ok(GENERIC_SS58_PREFIX)
        }
    }
}

/// Start the node with the flags of the config `file`: print the command, then
/// replace this process with the node (Unix) or wait for it and exit with its
/// status.
fn run_node(file: &Path, home: &Path) -> Result<()> {
    let text = std::fs::read_to_string(file).with_context(|| {
        format!(
            "cannot read {}; `storage-cli provider generate-config` writes it",
            file.display()
        )
    })?;
    let settings = config::parse(&text, config::Format::of(file))
        .with_context(|| format!("in {}", file.display()))?;
    let node = config::node_config(settings, &|name| std::env::var(name).ok(), home)
        .with_context(|| format!("in {}", file.display()))?;
    let dir = config::config_dir(file)?;
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let binary = config::find_node(
        node.command.as_deref(),
        &dir,
        exe_dir.as_deref(),
        std::env::var_os("PATH").as_deref(),
    )?;
    println!("{}", config::command_line(&binary, &node.flags));

    let mut command = std::process::Command::new(&binary);
    command.args(&node.flags).current_dir(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(anyhow::Error::new(command.exec())
            .context(format!("cannot start {}", binary.display())))
    }
    #[cfg(not(unix))]
    {
        let status = command
            .status()
            .with_context(|| format!("cannot start {}", binary.display()))?;
        std::process::exit(status.code().unwrap_or(1));
    }
}

/// Connect to the chain and sign with the sr25519 account of `seed`, which
/// is the provider's account on chain.
async fn connect(global: &GlobalArgs, seed: &str) -> Result<ProviderManager> {
    let signer = Signer::from_seed(seed).context("failed to derive keypair from SURI")?;
    let mut client = ProviderClient::new(build_config(global), signer.clone())?;
    client.connect().await?;
    let ss58_prefix = ss58_prefix(client.chain()?).await?;
    Ok(ProviderManager::new(client, &signer, ss58_prefix))
}

/// The chain's `System::SS58Prefix` constant: the prefix every address the
/// subcommand prints uses, so they match the chain's own tools.
async fn ss58_prefix(client: &SubstrateClient) -> Result<u16> {
    client
        .ss58_prefix()
        .await
        .context("failed to read the chain's SS58Prefix")
}

/// Create the keyfile and return its public part for printing: the keyfile
/// without `secretPhrase`, plus the path. The secret is only in the file,
/// which is the copy to back up; a terminal is often logged.
///
/// The keyfile records, in the field names `subkey generate --output-type
/// json` uses, the sr25519 submission account the provider is keyed by on
/// chain (`ss58Address`, `accountId`) and the key that `register` puts on
/// chain (`keyScheme`, `publicKey`).
fn generate_key(
    path: &Path,
    key_scheme: KeyScheme,
    words: usize,
    ss58_prefix: u16,
) -> Result<serde_json::Value> {
    let mnemonic = crate::provider::generate_mnemonic(words)?;
    let account = Signer::from_seed(&mnemonic)
        .context("failed to derive keypair from mnemonic")?
        .account_id();
    let public_key = ProviderKeypair::from_seed(&mnemonic, key_scheme)
        .map_err(anyhow::Error::msg)?
        .public_key_bytes();
    let mut output = serde_json::json!({
        "ss58Prefix": ss58_prefix,
        "ss58Address": account.to_ss58check_with_version(Ss58AddressFormat::custom(ss58_prefix)),
        "accountId": array_bytes::bytes2hex("0x", account.as_ref() as &[u8]),
        "keyScheme": key_scheme,
        "publicKey": array_bytes::bytes2hex("0x", public_key),
    });
    let mut keyfile = output.clone();
    keyfile["secretPhrase"] = mnemonic.into();
    crate::provider::write_keyfile(path, &serde_json::to_string_pretty(&keyfile)?)?;
    output["keyfile"] = path.display().to_string().into();
    Ok(output)
}

/// One `name: value` line per setting, in the pallet's field order.
fn print_settings(settings: &ProviderSettings) {
    let replica_sync_price = match settings.replica_sync_price {
        Some(price) => price.to_string(),
        None => "none (not accepting replicas)".to_string(),
    };
    println!("  min_duration: {}", settings.min_duration);
    println!("  max_duration: {}", settings.max_duration);
    println!("  price_per_byte: {}", settings.price_per_byte);
    println!("  accepting_primary: {}", settings.accepting_primary);
    println!("  replica_sync_price: {replica_sync_price}");
    println!("  accepting_extensions: {}", settings.accepting_extensions);
    println!("  max_capacity: {}", settings.max_capacity);
    println!("  min_agreement_bytes: {}", settings.min_agreement_bytes);
}

/// The block that included the transaction, for the outcome line.
fn included_in(block_hash: &sp_core::H256) -> String {
    format!(
        " (finalized in block {})",
        array_bytes::bytes2hex("0x", block_hash.0)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::tests::provider_keyfile;
    use sp_core::crypto::AccountId32;
    use sp_core::{sr25519, Pair};

    /// A generated mnemonic is a secret every signing scheme and the
    /// submission account derive from: the BIP39 phrase `generate_mnemonic`
    /// produces is the format `sp_core` parses.
    #[test]
    fn generated_mnemonic_derives_under_every_scheme() {
        let mnemonic = crate::provider::generate_mnemonic(12).unwrap();
        sr25519::Pair::from_string(&mnemonic, None).unwrap();
        for scheme in [
            KeyScheme::Sr25519,
            KeyScheme::Ed25519,
            KeyScheme::Ecdsa,
            KeyScheme::Eth,
        ] {
            let key = ProviderKeypair::from_seed(&mnemonic, scheme)
                .unwrap()
                .public_key_bytes();
            assert!(
                key.len() == 32 || key.len() == 33,
                "{scheme:?}: {}",
                key.len()
            );
        }
    }

    /// `generate-key` writes a JSON keyfile that `--keyfile` loads. The file
    /// records the requested scheme and the signing key of that scheme, so
    /// `register` and the node select the same key without a scheme flag.
    /// The account is the sr25519 account for every scheme, encoded with the
    /// requested SS58 prefix.
    #[test]
    fn generate_key_writes_a_loadable_keyfile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provider.json");

        let output = generate_key(&path, KeyScheme::Ecdsa, 24, 0).unwrap();
        let (seed, key_scheme) = provider_keyfile(path.clone()).signing_key(None).unwrap();
        assert_eq!(key_scheme, KeyScheme::Ecdsa);
        assert_eq!(seed.split(' ').count(), 24);
        let file: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(file["secretPhrase"], seed);
        assert_eq!(file["ss58Address"], output["ss58Address"]);
        assert_eq!(file["keyScheme"], "ecdsa");
        let signing_key = ProviderKeypair::from_seed(&seed, KeyScheme::Ecdsa)
            .unwrap()
            .public_key_bytes();
        assert_eq!(file["publicKey"], array_bytes::bytes2hex("0x", signing_key));
        assert_eq!(output["keyScheme"], file["keyScheme"]);
        assert_eq!(output["publicKey"], file["publicKey"]);

        let expected =
            AccountId32::from(sr25519::Pair::from_string(&seed, None).unwrap().public().0);
        let (decoded, format) =
            AccountId32::from_ss58check_with_version(output["ss58Address"].as_str().unwrap())
                .unwrap();
        assert_eq!(decoded, expected);
        assert_eq!(format, Ss58AddressFormat::custom(0));
        assert_eq!(output["ss58Prefix"], 0);
        assert_eq!(
            output["accountId"],
            array_bytes::bytes2hex("0x", expected.as_ref() as &[u8])
        );
        assert_eq!(output["keyfile"], path.display().to_string());
        assert!(output.get("secretPhrase").is_none());

        let err = generate_key(&path, KeyScheme::Ecdsa, 24, 0)
            .unwrap_err()
            .to_string();
        assert!(err.contains("exists"), "{err}");
    }

    fn write_config(dir: &Path, text: &str) -> PathBuf {
        let path = dir.join("provider.toml");
        std::fs::write(&path, text).unwrap();
        path
    }

    fn global(chain_rpc: &str, given: bool) -> GlobalArgs {
        crate::cli::Cli::try_parse_args(
            ["storage-cli"]
                .into_iter()
                .chain(given.then_some("--chain-rpc"))
                .chain(given.then_some(chain_rpc))
                .chain(["provider", "deregister"]),
        )
        .unwrap()
        .global
    }

    /// `register`, `update-settings` and `deregister` take the chain URL, the
    /// keyfile, the key scheme and the multiaddr from the config file. A
    /// value from a flag (or `CHAIN_RPC`) wins, and `--provider-suri` makes
    /// the file's keyfile unused.
    #[test]
    fn config_file_supplies_what_flags_leave_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(
            dir.path(),
            "[chain]\nchain_rpc = \"ws://file:1\"\n[identity]\nkeyfile = \"p.json\"\nkey_scheme = \"ed25519\"\n[http]\npublic_multiaddr = \"/ip4/9.9.9.9/tcp/1\"\n",
        );

        let mut file = ConfigValues::load(Some(&path), &global("ws://flag:2", false)).unwrap();
        assert_eq!(file.global.chain_rpc, "ws://file:1");
        let mut key = ProviderKey {
            provider_suri: None,
            provider_keyfile: None,
        };
        file.keyfile(&mut key);
        assert_eq!(key.provider_keyfile, Some(dir.path().join("p.json")));
        assert_eq!(file.key_scheme().unwrap(), Some(KeyScheme::Ed25519));
        assert_eq!(
            file.fallback("public_multiaddr", None, |d| d.public_multiaddr.clone()),
            Some("/ip4/9.9.9.9/tcp/1".to_string())
        );
        assert_eq!(
            file.fallback("public_multiaddr", Some("/ip4/1.1.1.1/tcp/2".into()), |d| d
                .public_multiaddr
                .clone()),
            Some("/ip4/1.1.1.1/tcp/2".to_string())
        );

        let mut file = ConfigValues::load(Some(&path), &global("ws://flag:2", true)).unwrap();
        assert_eq!(file.global.chain_rpc, "ws://flag:2");
        let mut key = ProviderKey {
            provider_suri: Some("//Alice".into()),
            provider_keyfile: None,
        };
        file.keyfile(&mut key);
        assert_eq!(key.provider_keyfile, None);
    }

    /// A broken default file is ignored with a warning, so flag-only
    /// commands keep working; the same file named with `--config` is an error.
    #[test]
    fn broken_file_is_ignored_unless_named() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(dir.path(), "chain_rpc = [\n");
        assert!(ConfigValues::load(Some(&path), &global("x", false)).is_err());
    }

    /// A file that is named must exist and parse; a bad `key_scheme` names
    /// its key.
    #[test]
    fn config_file_errors_name_the_problem() {
        let dir = tempfile::tempdir().unwrap();
        let err = ConfigValues::load(Some(&dir.path().join("none.toml")), &global("x", false))
            .err()
            .unwrap();
        assert!(format!("{err:#}").contains("cannot read"), "{err:#}");

        let path = write_config(dir.path(), "key_scheme = \"rsa\"\n");
        let mut file = ConfigValues::load(Some(&path), &global("x", false)).unwrap();
        let err = file.key_scheme().unwrap_err().to_string();
        assert!(err.contains("key_scheme"), "{err}");
    }

    /// `update-settings` submits the complete settings, so a setting without
    /// a flag must keep its on-chain value. Otherwise a price change would
    /// also reset the durations and the capacity.
    #[test]
    fn update_settings_flags_replace_only_their_settings() {
        let current = ProviderSettings {
            price_per_byte: 1,
            min_duration: 5,
            max_duration: 50,
            accepting_primary: true,
            replica_sync_price: Some(2),
            accepting_extensions: false,
            max_capacity: 4096,
            min_agreement_bytes: 16,
        };
        assert_eq!(SettingsUpdateArgs::default().apply(&current), current);

        let args = SettingsUpdateArgs {
            min_duration: Some(10),
            max_duration: Some(100),
            price_per_byte: Some(7),
            accepting_primary: Some(false),
            replica_sync_price: Some(3),
            accepting_extensions: Some(true),
            max_capacity: Some(1024),
            min_agreement_bytes: Some(32),
            no_replicas: false,
        };
        assert_eq!(
            args.apply(&current),
            ProviderSettings {
                price_per_byte: 7,
                min_duration: 10,
                max_duration: 100,
                accepting_primary: false,
                replica_sync_price: Some(3),
                accepting_extensions: true,
                max_capacity: 1024,
                min_agreement_bytes: 32,
            }
        );

        let args = SettingsUpdateArgs {
            no_replicas: true,
            ..Default::default()
        };
        assert_eq!(
            args.apply(&current),
            ProviderSettings {
                replica_sync_price: None,
                ..current
            }
        );
    }
}
